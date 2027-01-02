//! Room membership moderation: invite, knock, ban, unban, kick.

use serde_json::json;
use synapse_common::current_timestamp_millis;
use synapse_common::error::{ApiError, ApiResult};
use synapse_common::{generate_event_id, is_legal, JoinRule, Membership, TransitionCtx};
use synapse_storage::CreateEventParams;

#[cfg(feature = "friends")]
use super::friend_dm_sync::ModerationState;
use super::service::MembershipService;

impl MembershipService {
    /// See [`invite_user`].
    ///
    /// `reason` is the optional `reason` from the request body; when present it
    /// is copied into the `m.room.member` content verbatim (upstream Synapse
    /// only emits the key when the client supplied one).
    pub async fn invite_user(
        &self,
        room_id: &str,
        inviter_id: &str,
        invitee_id: &str,
        reason: Option<&str>,
    ) -> ApiResult<()> {
        if !self
            .room_storage
            .room_exists(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check room", e))?
        {
            return Err(ApiError::not_found("Room not found".to_string()));
        }

        // Invite policy: the room's invite lists, the invitee's own MSC4155
        // account policy, and the MSC4284 policy server. Checked here — before
        // the remote-invite branch below — because that branch returns early,
        // and a remote invitee must not be a way around the policy.
        self.authorize_invite_policy(room_id, inviter_id, invitee_id).await?;

        // Authorisation and state-machine validation must run for remote invitees
        // too: the federation branch must never bypass the inviter's power level
        // or invite transition rules.
        self.room_auth.can_invite_user(room_id, inviter_id).await?;
        match self.db_pool.as_ref() {
            Some(pool) => {
                crate::room::space::SpaceService::authorize_space_room_invite_from_pool(pool, room_id, inviter_id)
                    .await?;
            }
            #[cfg(any(test, feature = "test-utils"))]
            None => {}
            #[cfg(not(any(test, feature = "test-utils")))]
            None => {
                return Err(ApiError::internal("Space invite authorization requires a database pool"));
            }
        }
        let (from, target_is_banned) = self.resolve_membership_from(room_id, invitee_id).await?;
        let ctx =
            TransitionCtx::state_only(JoinRule::Invite, /* actor_is_target */ false, target_is_banned, false);
        is_legal(from, Membership::Invite, &ctx)?;

        // If the invitee is on a remote server, use the federation invite
        // flow instead of the local invite path.
        if self.is_remote_user(invitee_id) {
            return self.invite_user_via_federation(room_id, inviter_id, invitee_id, reason).await;
        }

        // U-2: moderation ⇒ active predicate. A deactivated account must not be
        // invitable (it can never accept).
        if !self
            .user_storage
            .active_user_exists(invitee_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check user existence", e))?
        {
            return Err(ApiError::not_found("User not found".to_string()));
        }

        // Admission runs before the state change so a refusal leaves no residue.
        let event_id = generate_event_id(&self.server_name);
        let mut invite_content = json!({
            "membership": "invite",
            "displayname": invitee_id.trim_start_matches('@').split(':').next().unwrap_or(invitee_id),
        });
        if let Some(reason) = reason {
            invite_content["reason"] = json!(reason);
        }
        let invite_content =
            self.admit_membership_event(room_id, &event_id, inviter_id, invitee_id, invite_content, true).await?;

        // PRF-01: the invite projection (`room_memberships`), the summary row and
        // the authoritative `m.room.member` state event must land together. The
        // previous three auto-commit writes could leave an invite with no state
        // event (a "ghost invite": visible in `/sync` and the room summary, but
        // unreplayable, so `/state` and federation both report the user as not
        // invited). Same shape as `join_room_with_reason`.
        let invite_event = {
            let mut tx = match self.db_pool.as_ref() {
                Some(pool) => Some(
                    pool.begin()
                        .await
                        .map_err(|e| ApiError::internal_with_cause("Failed to begin invite transaction", e))?,
                ),
                None => None,
            };

            let member = self
                .member_storage
                .add_member(room_id, invitee_id, "invite", None, None, Some(inviter_id), tx.as_mut())
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to create invite membership", e))?;

            // I-01: keep the `room_summary_members` projection in sync with the
            // authoritative `room_memberships` row, inside the same transaction.
            let request = synapse_storage::room_summary::CreateSummaryMemberRequest {
                room_id: room_id.to_string(),
                user_id: invitee_id.to_string(),
                display_name: None,
                avatar_url: None,
                membership: "invite".to_string(),
                is_hero: None,
                last_active_ts: member.joined_ts.or(member.updated_ts),
            };
            if let Some(tx) = tx.as_mut() {
                self.room_summary_service
                    .add_member_in_tx(request, tx)
                    .await
                    .map_err(|e| ApiError::internal_with_context("Failed to update room summary on invite", &e))?;
            } else if let Err(e) = self.room_summary_service.add_member(request).await {
                ::tracing::warn!(
                    room_id = %room_id,
                    user_id = %invitee_id,
                    error = %e,
                    "Failed to update room summary member for invite (no shared tx — best effort)"
                );
            }

            let invite_event = self
                .create_membership_event(
                    CreateEventParams {
                        event_id,
                        room_id: room_id.to_string(),
                        user_id: inviter_id.to_string(),
                        event_type: "m.room.member".to_string(),
                        content: invite_content,
                        state_key: Some(invitee_id.to_string()),
                        origin_server_ts: current_timestamp_millis(),
                        redacts: None,
                    },
                    tx.as_mut(),
                )
                .await?;

            if let Some(tx) = tx {
                tx.commit()
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to commit invite transaction", e))?;
            }

            invite_event
        };

        // The row is only visible after the commit above, so post-commit
        // decorators run here — the same contract the join path follows.
        // Invalidate room-state cache after membership state change.
        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;

        // P0-2: fold the committed invite into the room's resolved-state record.
        self.project_member_state(room_id, &invite_event.event_id, invitee_id).await;

        // O-14：投影完成后再唤醒 long-poll，确保 sliding sync 读到新 membership。
        self.event_writer.on_event_committed(&invite_event).await;

        // Enqueue the invite event for matching application services.
        self.dispatch_appservice_event(&invite_event).await;

        // Best-effort: sign and broadcast the invite event to federation peers.
        if let Err(e) = self.sign_and_broadcast_event(&invite_event).await {
            ::tracing::warn!(
                room_id = %room_id,
                inviter_id = %inviter_id,
                invitee_id = %invitee_id,
                error = %e,
                "Failed to sign and broadcast invite event"
            );
        }

        Ok(())
    }

    /// See [`knock_room`].
    pub async fn knock_room(&self, room_id: &str, user_id: &str, reason: Option<&str>) -> ApiResult<()> {
        if !self
            .room_storage
            .room_exists(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check room", e))?
        {
            return Err(ApiError::not_found("Room not found".to_string()));
        }

        let join_rule = self.resolve_join_rule(room_id).await?;
        let (from, target_is_banned) = self.resolve_membership_from(room_id, user_id).await?;

        // Idempotent no-op: already knocking.
        if from == Some(Membership::Knock) {
            return Ok(());
        }

        // B-3: a blocked user must not be admitted through the knock path either.
        self.invite_policy_gate.check_join_allowed(room_id, user_id).await?;

        // Delegate the state-machine verdict (join-rule allows knock, not
        // already joined/invited/banned) to the single transition rulebook.
        let ctx = TransitionCtx::state_only(join_rule, /* actor_is_target */ true, target_is_banned, false);
        is_legal(from, Membership::Knock, &ctx)?;

        // Third-party event admission (Synapse `check_event_allowed`), consulted
        // *before* the membership state change so a refusal leaves no residue.
        let event_id = generate_event_id(&self.server_name);
        let knock_content = json!({
            "membership": "knock",
            "reason": reason.unwrap_or_default(),
        });
        let knock_content =
            self.admit_membership_event(room_id, &event_id, user_id, user_id, knock_content, true).await?;

        self.member_storage
            .add_member(room_id, user_id, "knock", None, reason, None, None)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create knock event", e))?;

        // Persist the m.room.member PDU so the federation broadcast path can
        // read back the graph fields (depth / prev_events / auth_events) and
        // sign a complete PDU for remote servers — the same flow `invite_user`
        // and `ban_user` use.
        let knock_event = self
            .event_writer
            .create_event(
                CreateEventParams {
                    event_id,
                    room_id: room_id.to_string(),
                    user_id: user_id.to_string(),
                    event_type: "m.room.member".to_string(),
                    content: knock_content,
                    state_key: Some(user_id.to_string()),
                    origin_server_ts: current_timestamp_millis(),
                    redacts: None,
                },
                None,
            )
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to record m.room.member knock event", e))?;

        // Invalidate room-state cache after membership state change.
        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;

        // P0-2: fold the committed knock into the room's resolved-state record.
        self.project_member_state(room_id, &knock_event.event_id, user_id).await;

        // Best-effort: sign and broadcast the knock event to federation peers.
        if let Err(e) = self.sign_and_broadcast_event(&knock_event).await {
            ::tracing::warn!(
                room_id = %room_id,
                user_id = %user_id,
                error = %e,
                "Failed to sign and broadcast knock event"
            );
        }

        Ok(())
    }

    /// See [`ban_user`]. Gates run here; persistence/event/broadcast live in
    /// [`Self::apply_moderation_transition`], shared with the admin endpoint.
    pub async fn ban_user(&self, room_id: &str, user_id: &str, banned_by: &str, reason: Option<&str>) -> ApiResult<()> {
        if !self
            .room_storage
            .room_exists(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check room", e))?
        {
            return Err(ApiError::not_found("Room not found".to_string()));
        }

        // BUS-15: a deactivated account may still be a joined member and must be
        // bannable/kickable; the "active" predicate only gates *new* activity.
        if !self
            .user_storage
            .user_exists(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check user existence", e))?
        {
            return Err(ApiError::not_found("User not found".to_string()));
        }

        self.room_auth.can_ban_user(room_id, banned_by, user_id).await?;

        // State-machine gate: reject self-ban. Power level and creator
        // protection were enforced by `can_ban_user` above.
        let (from, _) = self.resolve_membership_from(room_id, user_id).await?;
        let ctx =
            TransitionCtx::state_only(JoinRule::Invite, /* actor_is_target */ banned_by == user_id, false, false);
        is_legal(from, Membership::Ban, &ctx)?;

        // Third-party event admission (Synapse `check_event_allowed`), consulted
        // *before* the membership state change so a refusal leaves no residue.
        let event_id = generate_event_id(&self.server_name);
        let content = json!({
            "membership": "ban",
            "reason": reason.unwrap_or("")
        });
        let content = self.admit_membership_event(room_id, &event_id, banned_by, user_id, content, true).await?;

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

    /// See [`unban_user`].
    pub async fn unban_user(
        &self,
        room_id: &str,
        user_id: &str,
        unbanned_by: &str,
        reason: Option<&str>,
    ) -> ApiResult<()> {
        self.room_auth.can_unban_user(room_id, unbanned_by, user_id).await?;

        // `to = leave` cannot tell unban from kick, so the endpoint's intent
        // supplies the precondition: only a banned user can be unbanned.
        let (_from, target_is_banned) = self.resolve_membership_from(room_id, user_id).await?;
        if !target_is_banned {
            return Err(ApiError::bad_request("User is not banned from this room".to_string()));
        }

        // Third-party event admission (Synapse `check_event_allowed`), consulted
        // *before* the membership state change so a refusal leaves no residue.
        let event_id = generate_event_id(&self.server_name);
        let content = json!({
            "membership": "leave",
            "reason": reason.unwrap_or("")
        });
        let content = self.admit_membership_event(room_id, &event_id, unbanned_by, user_id, content, true).await?;

        self.apply_moderation_transition(
            room_id,
            ModerationAction {
                target: user_id,
                actor: unbanned_by,
                transition: ModerationTransition::Unban,
                reason,
                content,
                event_id,
            },
        )
        .await
    }

    /// See [`kick_user`].
    pub async fn kick_user(
        &self,
        room_id: &str,
        target_user_id: &str,
        kicked_by: &str,
        reason: Option<&str>,
    ) -> ApiResult<()> {
        if !self
            .room_storage
            .room_exists(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check room existence", e))?
        {
            return Err(ApiError::not_found("Room not found".to_string()));
        }

        // BUS-15: same as ban — deactivated accounts still need to be kicked out
        // of rooms a moderator controls.
        if !self
            .user_storage
            .user_exists(target_user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check user existence", e))?
        {
            return Err(ApiError::not_found("User not found".to_string()));
        }

        self.room_auth.can_kick_user(room_id, kicked_by, target_user_id).await?;

        // Kick only applies to join / invite / knock; a banned user must be
        // unbanned first, and `to = leave` cannot tell kick from unban.
        let (from, _) = self.resolve_membership_from(room_id, target_user_id).await?;
        if !matches!(from, Some(Membership::Join | Membership::Invite | Membership::Knock)) {
            // BIZ-02：与 Synapse 对齐——目标不在房间内属权限语义错误（403），不是请求格式错误。
            return Err(ApiError::forbidden("User is not currently in the room".to_string()));
        }

        // Third-party event admission (Synapse `check_event_allowed`), consulted
        // *before* the membership state change so a refusal leaves no residue.
        let event_id = generate_event_id(&self.server_name);
        let content = json!({
            "membership": "leave",
            "reason": reason.unwrap_or("")
        });
        let content = self.admit_membership_event(room_id, &event_id, kicked_by, target_user_id, content, true).await?;

        self.apply_moderation_transition(
            room_id,
            ModerationAction {
                target: target_user_id,
                actor: kicked_by,
                transition: ModerationTransition::Kick,
                reason,
                content,
                event_id,
            },
        )
        .await
    }

    /// Persist **and** broadcast one moderation transition — the tail the client
    /// endpoints reach after their gates and the admin endpoints reach directly.
    /// One `m.room.member` event sent by `actor`, one counter/summary update,
    /// one broadcast, one friend-DM sync, for both callers.
    #[cfg_attr(not(feature = "friends"), allow(unused_variables))]
    pub(super) async fn apply_moderation_transition(
        &self,
        room_id: &str,
        action: ModerationAction<'_>,
    ) -> ApiResult<()> {
        let ModerationAction { target, actor, transition, reason, content, event_id } = action;
        let was_joined = self.get_room_membership(room_id, target).await?.as_deref() == Some("join");

        // BUS-03: the membership projection, the summary refresh and the
        // authoritative `m.room.member` event must land in one transaction.
        // Writing the projection first left a banned/kicked member with no
        // state event if the event write failed. Without a DB pool (test_mocks)
        // we fall back to auto-commit for every write.
        let mut tx = match self.db_pool.as_ref() {
            Some(pool) => Some(
                pool.begin()
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to begin moderation transaction", e))?,
            ),
            None => None,
        };

        match transition {
            ModerationTransition::Ban => {
                if let Some(tx) = tx.as_mut() {
                    self.member_storage
                        .ban_member_in_tx(room_id, target, actor, tx)
                        .await
                        .map_err(|e| ApiError::internal_with_cause("Failed to ban user", e))?;
                    // `/rooms/{id}/members` reports the reason from this column.
                    if let Some(reason) = reason {
                        self.member_storage
                            .set_ban_reason_in_tx(room_id, target, Some(reason), tx)
                            .await
                            .map_err(|e| ApiError::internal_with_cause("Failed to record ban reason", e))?;
                    }
                } else {
                    self.member_storage
                        .ban_member(room_id, target, actor)
                        .await
                        .map_err(|e| ApiError::internal_with_cause("Failed to ban user", e))?;
                    if let Some(reason) = reason {
                        self.member_storage
                            .set_ban_reason(room_id, target, Some(reason))
                            .await
                            .map_err(|e| ApiError::internal_with_cause("Failed to record ban reason", e))?;
                    }
                }
            }
            ModerationTransition::Unban => {
                if let Some(tx) = tx.as_mut() {
                    self.member_storage
                        .unban_member_in_tx(room_id, target, tx)
                        .await
                        .map_err(|e| ApiError::internal_with_cause("Failed to unban user", e))?;
                } else {
                    self.member_storage
                        .unban_member(room_id, target)
                        .await
                        .map_err(|e| ApiError::internal_with_cause("Failed to unban user", e))?;
                }
            }
            ModerationTransition::Kick => {
                self.member_storage
                    .remove_member(room_id, target, tx.as_mut())
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to kick user", e))?;
            }
        }

        // Only a transition out of `join` moves the counter (unban cannot).
        if was_joined && matches!(transition, ModerationTransition::Ban | ModerationTransition::Kick) {
            self.room_storage
                .decrement_member_count(room_id, tx.as_mut())
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to update member count", e))?;
        }
        // I-01: a banned/kicked user must leave the room summary projection.
        self.remove_summary_member_projection(room_id, target, tx.as_mut()).await?;

        let event = self
            .create_membership_event(
                CreateEventParams {
                    event_id,
                    room_id: room_id.to_string(),
                    user_id: actor.to_string(),
                    event_type: "m.room.member".to_string(),
                    content,
                    state_key: Some(target.to_string()),
                    origin_server_ts: current_timestamp_millis(),
                    redacts: None,
                },
                tx.as_mut(),
            )
            .await?;

        if let Some(tx) = tx {
            tx.commit()
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to commit moderation transaction", e))?;
        }

        // Invalidate room-state cache after membership state change.
        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;

        // P0-2: fold the committed moderation event into the resolved-state record.
        self.project_member_state(room_id, &event.event_id, target).await;

        // 与 invite / leave 路径一致：投影完成后再通知 Sliding Sync 长轮询，
        // 否则被踢/封禁用户看到的是投影前的旧 membership。
        self.event_writer.on_event_committed(&event).await;

        // Best-effort: sign and broadcast to federation peers.
        if let Err(e) = self.sign_and_broadcast_event(&event).await {
            ::tracing::warn!(
                room_id = %room_id,
                target = %target,
                error = %e,
                "Failed to sign and broadcast moderation event"
            );
        }

        #[cfg(feature = "friends")]
        {
            let state = match transition {
                ModerationTransition::Ban => ModerationState::Banned,
                ModerationTransition::Unban => ModerationState::Unbanned,
                ModerationTransition::Kick => ModerationState::Kicked,
            };
            self.sync_friend_dm_moderation(room_id, target, state, actor, reason).await;
        }

        Ok(())
    }
}

/// The intent behind a transition (`Unban` also stores `leave`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModerationTransition {
    Ban,
    Unban,
    Kick,
}

/// One transition's inputs — bundled so the helper keeps a small signature.
pub(super) struct ModerationAction<'a> {
    pub target: &'a str,
    pub actor: &'a str,
    pub transition: ModerationTransition,
    pub reason: Option<&'a str>,
    pub content: serde_json::Value,
    pub event_id: String,
}

#[cfg(test)]
#[path = "moderation_tests.rs"]
mod tests;
