//! 房间加入流程（`join_room_inner` 与其 admin force-join 入口）。
//!
//! 从 `actions.rs` 抽出：加入路径要同时处理准入判定、事件写入、投影、联邦
//! 广播，单独成文件后 `actions.rs` 才能继续待在行数棘轮之下。

use serde_json::json;
use synapse_common::current_timestamp_millis;
use synapse_common::error::{ApiError, ApiResult};
use synapse_common::{generate_event_id, is_legal, JoinRule, Membership, TransitionCtx};
use synapse_storage::CreateEventParams;

use super::service::MembershipService;

impl MembershipService {
    /// Admin force-join: admit `user_id` **regardless of the room's join rules**.
    ///
    /// 上游 `POST /_synapse/admin/v1/join/{room_id_or_alias}` 的承诺是"无视
    /// join_rules 把用户加入房间"。此前管理端直接调用 `join_room`，invite-only
    /// 房间照走状态机 → 403，端点承诺与实际行为不符（管理员"强制加入"并未强制）。
    ///
    /// 被绕过的是**准入判定**（join_rules / blocked / policy server）；房间存在、
    /// 账号未停用仍是硬前提。
    pub async fn force_join_room(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        self.join_room_inner(room_id, user_id, None, None, true).await
    }

    /// Shared join path; `force` skips the admission gates (see
    /// [`force_join_room`](Self::force_join_room)).
    #[::tracing::instrument(skip(self, third_party_signed))]
    pub(super) async fn join_room_inner(
        &self,
        room_id: &str,
        user_id: &str,
        reason: Option<&str>,
        third_party_signed: Option<&serde_json::Value>,
        force: bool,
    ) -> ApiResult<()> {
        if !self
            .room_storage
            .room_exists(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check room", e))?
        {
            return Err(ApiError::not_found("Room not found".to_string()));
        }

        // U-2: joining is an authorization path ("may this account act") ⇒
        // active predicate; a deactivated account must not join a room.
        if !self
            .user_storage
            .active_user_exists(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check user existence", e))?
        {
            return Err(ApiError::not_found("User not found".to_string()));
        }

        let (from, target_is_banned) = self.resolve_membership_from(room_id, user_id).await?;

        // Idempotent no-op: already joined — don't emit a duplicate join event.
        if from == Some(Membership::Join) {
            return Ok(());
        }

        let mut restricted_join_authorized = false;
        if !force {
            let (join_rule, _allow_rooms) = self.resolve_join_rule_and_allow(room_id).await?;

            // B-3: a blocked user is not admitted, even into a public room. The
            // invite gate only covers invitations, so joins/knocks need their own
            // check on the room and global blocklists.
            self.invite_policy_gate.check_join_allowed(room_id, user_id).await?;

            // Delegate the state-machine verdict to the shared membership rulebook;
            // restricted / knock_restricted joins also need the MSC3083 `allow` check.
            if matches!(join_rule, JoinRule::Restricted | JoinRule::KnockRestricted) {
                restricted_join_authorized = self.is_restricted_join_authorized(room_id, user_id).await?;
            }
            let ctx = TransitionCtx::state_only(
                join_rule,
                /* actor_is_target */ true,
                target_is_banned,
                restricted_join_authorized,
            );
            is_legal(from, Membership::Join, &ctx)?;

            // MSC4284: consult the policy server before persisting the join.
            // Placed after the state-machine gate so we don't issue an HTTP request
            // for joins that are already rejected locally. No-op when no policy
            // service is configured.
            self.check_join_policy(room_id, user_id).await?;
        }

        // Third-party event admission (Synapse `check_event_allowed`), consulted
        // *before* the membership state change so a refusal leaves no residue.
        let event_id = generate_event_id(&self.server_name);
        let mut join_content = json!({
            "membership": "join",
            "displayname": user_id.trim_start_matches('@').split(':').next().unwrap_or(user_id),
        });
        if let Some(reason) = reason.map(str::trim).filter(|reason| !reason.is_empty()) {
            join_content["reason"] = serde_json::Value::String(reason.to_string());
        }
        // B-25: the spec's `third_party_signed` object is opaque signature
        // material issued by the identity server; it belongs in the join
        // event content so other servers can verify the 3PID invitation.
        if let Some(third_party_signed) = third_party_signed {
            join_content["third_party_signed"] = third_party_signed.clone();
        }
        // BIZ-01 / MSC3083: restricted joins must advertise the authorising user.
        self.add_join_authorisation(restricted_join_authorized, room_id, &mut join_content).await?;
        let join_content =
            self.admit_membership_event(room_id, &event_id, user_id, user_id, join_content, true).await?;

        // A.2 / BUS-03: the membership projection, the summary refresh **and**
        // the authoritative `m.room.member` state event must land in one
        // transaction. Committing the projection first and writing the event
        // afterwards left a "ghost member" if the event write failed: the user
        // was in `room_memberships` but no state event justified it. Without a
        // DB pool (test_mocks) we fall back to auto-commit for every write.
        let join_event = {
            let mut tx = match self.db_pool.as_ref() {
                Some(pool) => Some(
                    pool.begin()
                        .await
                        .map_err(|e| ApiError::internal_with_cause("Failed to begin join transaction", e))?,
                ),
                None => None,
            };

            self.member_storage
                .add_member(room_id, user_id, "join", None, None, None, tx.as_mut())
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to join room", e))?;

            self.room_storage
                .increment_member_count(room_id, tx.as_mut())
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to update member count", e))?;

            // I-01: keep the `room_summary_members` projection in sync with the
            // authoritative `room_memberships` row. Inside the same transaction
            // when a pool is available; best-effort for pool-less test setups.
            let summary_request = synapse_storage::room_summary::CreateSummaryMemberRequest {
                room_id: room_id.to_string(),
                user_id: user_id.to_string(),
                display_name: None,
                avatar_url: None,
                membership: "join".to_string(),
                is_hero: None,
                last_active_ts: None,
            };
            if let Some(tx) = tx.as_mut() {
                self.room_summary_service
                    .add_member_in_tx(summary_request, tx)
                    .await
                    .map_err(|e| ApiError::internal_with_context("Failed to update room summary on join", &e))?;
            } else if let Err(e) = self.room_summary_service.add_member(summary_request).await {
                ::tracing::warn!(
                    room_id = %room_id,
                    user_id = %user_id,
                    error = %e,
                    "Failed to update room summary member on join (no shared tx — best effort)"
                );
            }

            let join_event = self
                .create_membership_event(
                    CreateEventParams {
                        event_id,
                        room_id: room_id.to_string(),
                        user_id: user_id.to_string(),
                        event_type: "m.room.member".to_string(),
                        content: join_content,
                        state_key: Some(user_id.to_string()),
                        origin_server_ts: current_timestamp_millis(),
                        redacts: None,
                    },
                    tx.as_mut(),
                )
                .await?;

            if let Some(tx) = tx {
                tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit join transaction", e))?;
            }

            join_event
        };

        // The row is only visible after the commit above, so post-commit
        // decorators run here — the same contract `MessagesService` follows.
        // Invalidate room-state cache after membership state change.
        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;

        // P0-2: fold the committed join into the room's resolved-state record.
        self.project_member_state(room_id, &join_event.event_id, user_id).await;

        // O-14：通知必须放在 membership 投影完成之后。否则 `on_event_committed`
        // 会先唤醒 parked 的 sliding sync，让它在 record 仍是旧 invite 时构建并缓存
        // 房间状态；客户端看到旧 invite 后，直到下一个状态事件才刷新。
        self.event_writer.on_event_committed(&join_event).await;

        // P2-3: bump the joiner's device-list stream entry. `/sync` derives
        // `device_lists.changed` by filtering this table to shared rooms, so a
        // user who uploaded keys *before* joining leaves no row after other
        // members' tokens and their clients would never re-fetch the new
        // member's keys — messages from the new member then fail to decrypt
        // (upstream #20487). The membership row is already committed at this
        // point, so a failure here must not fail the join; it is recorded with
        // an error (not a warning) because a silent miss reintroduces the bug.
        if let Some(device_list_storage) = self.device_list_storage.as_ref() {
            if let Err(e) = device_list_storage.record_device_list_change(user_id, None, "changed").await {
                ::tracing::error!(
                    room_id = %room_id,
                    user_id = %user_id,
                    error = %e,
                    "Failed to record device-list change for joined member; \
                     peers may not re-fetch this user's keys"
                );
            }
        }

        // Enqueue the join event for matching application services.
        self.dispatch_appservice_event(&join_event).await;

        // P2-1: 转发本房间历史 megolm 会话密钥（未配置服务端 megolm 时是空操作）。
        synapse_e2ee::key_rotation::forward::forward_keys_for_new_member(room_id, user_id).await;

        // Best-effort: sign and broadcast the join event to federation peers.
        if let Err(e) = self.sign_and_broadcast_event(&join_event).await {
            ::tracing::warn!(
                room_id = %room_id,
                user_id = %user_id,
                error = %e,
                "Failed to sign and broadcast join event"
            );
        }

        Ok(())
    }
}
