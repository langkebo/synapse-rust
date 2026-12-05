//! Room membership actions: join, leave, forget.

use crate::common::error::{ApiError, ApiErrorKind, ApiResult};
use serde_json::json;
use synapse_common::current_timestamp_millis;
use synapse_common::{generate_event_id, is_legal, JoinRule, Membership, TransitionCtx};
use synapse_storage::CreateEventParams;

use super::service::{MembershipService, RoomLocality};

impl MembershipService {
    /// Join a room, automatically detecting whether the room is local or
    /// remote.  For remote rooms, delegates to the federation make_join /
    /// send_join flow.  `via_servers` is used to select the destination
    /// homeserver for federation joins; if empty, the server name embedded
    /// in the room ID is used.
    #[::tracing::instrument(skip(self, via_servers))]
    pub async fn join_room_with_via_servers(
        &self,
        room_id: &str,
        user_id: &str,
        via_servers: &[String],
    ) -> ApiResult<()> {
        self.join_room_with_via_servers_and_reason(room_id, user_id, via_servers, None, None).await
    }

    /// [`join_room_with_via_servers`](Self::join_room_with_via_servers) plus the
    /// optional client-supplied `reason` and `third_party_signed` object, both
    /// of which the spec places in the join event's `content`.
    #[::tracing::instrument(skip(self, via_servers, third_party_signed))]
    pub async fn join_room_with_via_servers_and_reason(
        &self,
        room_id: &str,
        user_id: &str,
        via_servers: &[String],
        reason: Option<&str>,
        third_party_signed: Option<&serde_json::Value>,
    ) -> ApiResult<()> {
        // If the room already exists locally, use the local join path.
        let room_exists = self
            .room_storage
            .room_exists(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check room existence", e))?;

        if room_exists {
            return self.join_room_with_reason(room_id, user_id, reason, third_party_signed).await;
        }

        // Room doesn't exist locally — try federation join.
        // Pick a destination server: prefer the first via_server, otherwise
        // use the server name embedded in the room ID.
        let destination = via_servers
            .first()
            .cloned()
            .or_else(|| {
                // For legacy room IDs (`!<id>:server`), extract the server portion.
                // For v12+ domainless room IDs (`!<id>`), this returns None.
                room_id.rsplit_once(':').map(|(_, srv)| srv.to_string())
            })
            .ok_or_else(|| {
                if via_servers.is_empty() {
                    // Domainless room IDs require explicit via servers for federation joins.
                    ApiError::bad_request(
                        "Cannot join remote room: no destination server available. \
                         Domainless room IDs (v12+) require explicit via servers for federation joins."
                            .to_string(),
                    )
                } else {
                    ApiError::bad_request("Cannot join remote room: no destination server available".to_string())
                }
            })?;

        self.join_room_via_federation_with_reason(&destination, room_id, user_id, reason, third_party_signed).await
    }

    /// See [`join_room`].
    #[::tracing::instrument(skip(self))]
    pub async fn join_room(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        self.join_room_with_reason(room_id, user_id, None, None).await
    }

    /// [`join_room`](Self::join_room) with the optional client-supplied `reason`
    /// and `third_party_signed` object recorded in the `m.room.member` event
    /// content.
    #[::tracing::instrument(skip(self, third_party_signed))]
    pub async fn join_room_with_reason(
        &self,
        room_id: &str,
        user_id: &str,
        reason: Option<&str>,
        third_party_signed: Option<&serde_json::Value>,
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

        let (join_rule, _allow_rooms) = self.resolve_join_rule_and_allow(room_id).await?;
        let (from, target_is_banned) = self.resolve_membership_from(room_id, user_id).await?;

        // Idempotent no-op: already joined — don't emit a duplicate join event.
        if from == Some(Membership::Join) {
            return Ok(());
        }

        // B-3: a blocked user is not admitted, even into a public room. The
        // invite gate only covers invitations, so joins/knocks need their own
        // check on the room and global blocklists.
        self.invite_policy_gate.check_join_allowed(room_id, user_id).await?;

        // Delegate the state-machine verdict to the single membership-transition
        // rulebook. Joins need no power level, so the state-only ctx is exact.
        // For restricted / knock_restricted rooms, resolve whether the joiner
        // satisfies an `allow` condition (MSC3083: `join` membership in one of
        // the allowed spaces). Non-restricted rules skip the extra lookup.
        let restricted_join_authorized = if matches!(join_rule, JoinRule::Restricted | JoinRule::KnockRestricted) {
            self.is_restricted_join_authorized(room_id, user_id).await?
        } else {
            false
        };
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
                .event_writer
                .create_event(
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
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to record m.room.member join event", e))?;

            if let Some(tx) = tx {
                tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit join transaction", e))?;
            }

            join_event
        };

        // The row is only visible after the commit above, so post-commit
        // decorators run here — the same contract `MessagesService` follows.
        self.event_writer.on_event_committed(&join_event).await;

        // Invalidate room-state cache after membership state change.
        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;

        // P0-2: fold the committed join into the room's resolved-state record.
        self.project_member_state(room_id, &join_event.event_id, user_id).await;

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

    /// See [`leave_room`].
    #[::tracing::instrument(skip(self))]
    pub async fn leave_room(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        // Locality comes from the room's ownership records, never from the id:
        // a room v12 id carries no server at all (G-21).
        if let RoomLocality::Remote { destinations } = self.room_locality(room_id).await? {
            return self.leave_remote_room(&destinations, room_id, user_id).await;
        }

        let existing_member = self
            .member_storage
            .get_room_member(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check membership before leave", e))?;

        // State-machine gate: reject leaving a room you were never in. Delegated
        // to the shared rulebook (synapse_common::membership_transition) so the
        // client handlers and the federation inbound path share one rulebook.
        let (from, target_is_banned) = self.resolve_membership_from(room_id, user_id).await?;
        let ctx = TransitionCtx::state_only(JoinRule::Invite, /* actor_is_target */ true, target_is_banned, false);
        is_legal(from, Membership::Leave, &ctx)?;

        // Third-party event admission (Synapse `check_event_allowed`), consulted
        // *before* the membership state change so a refusal leaves no residue.
        let event_id = generate_event_id(&self.server_name);
        let leave_content = self
            .admit_membership_event(room_id, &event_id, user_id, user_id, json!({ "membership": "leave" }), true)
            .await?;

        // A.2 / BUS-03: the membership write, the summary refresh and the
        // `m.room.member` state event share one transaction so a partial
        // failure cannot leave a stale membership row (or a member without a
        // state event). Without a DB pool (test_mocks) every write auto-commits.
        let leave_event = {
            let mut tx = match self.db_pool.as_ref() {
                Some(pool) => Some(
                    pool.begin()
                        .await
                        .map_err(|e| ApiError::internal_with_cause("Failed to begin leave transaction", e))?,
                ),
                None => None,
            };

            self.member_storage
                .remove_member(room_id, user_id, tx.as_mut())
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to leave room", e))?;

            if existing_member.as_ref().is_some_and(|member| member.membership == "join") {
                self.room_storage
                    .decrement_member_count(room_id, tx.as_mut())
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to update member count", e))?;
            }

            // I-01: drop the summary projection row in the same transaction so a
            // departed member cannot keep the room visible in `/summaries`.
            self.remove_summary_member_projection(room_id, user_id, tx.as_mut()).await?;

            let leave_event = self
                .event_writer
                .create_event(
                    CreateEventParams {
                        event_id,
                        room_id: room_id.to_string(),
                        user_id: user_id.to_string(),
                        event_type: "m.room.member".to_string(),
                        content: leave_content,
                        state_key: Some(user_id.to_string()),
                        origin_server_ts: current_timestamp_millis(),
                        redacts: None,
                    },
                    tx.as_mut(),
                )
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to record m.room.member leave event", e))?;

            if let Some(tx) = tx {
                tx.commit()
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to commit leave transaction", e))?;
            }

            leave_event
        };

        self.event_writer.on_event_committed(&leave_event).await;

        // Invalidate room-state cache after membership state change.
        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;

        // P0-2: fold the committed leave into the room's resolved-state record.
        self.project_member_state(room_id, &leave_event.event_id, user_id).await;

        // Best-effort: sign and broadcast the leave event to federation peers.
        if let Err(e) = self.sign_and_broadcast_event(&leave_event).await {
            ::tracing::warn!(
                room_id = %room_id,
                user_id = %user_id,
                error = %e,
                "Failed to sign and broadcast leave event"
            );
        }

        // Forward secrecy: when a member leaves a LOCAL encrypted room, mark the
        // room's megolm session for rotation so the departed member cannot
        // decrypt future messages. Remote rooms return early above.
        self.trigger_key_rotation_on_leave(room_id, user_id).await;

        Ok(())
    }

    /// Leave a **remote** room by trying its resident servers in order.
    ///
    /// A room can have several residents, so the destination is a list (derived
    /// from the room's ownership records by
    /// [`room_locality`](Self::room_locality)) rather than a single server
    /// guessed from the room id. Candidates are tried best-first until one
    /// completes the make_leave / send_leave exchange.
    ///
    /// Only a failure of the *federation exchange* is retried against the next
    /// candidate: `BadRequest` / `Forbidden` are produced by the ACL check,
    /// make_leave, template validation and send_leave, all of which run before
    /// any local write, so a retry cannot corrupt local state. Any other error
    /// kind comes from signing or local persistence, which happens after the
    /// remote exchange; it is surfaced immediately instead of being replayed
    /// against another resident.
    async fn leave_remote_room(&self, destinations: &[String], room_id: &str, user_id: &str) -> ApiResult<()> {
        let mut last_error: Option<ApiError> = None;
        for destination in destinations {
            match self.leave_room_via_federation(destination, room_id, user_id).await {
                Ok(()) => return Ok(()),
                Err(err) => {
                    let retryable = matches!(err.kind, ApiErrorKind::BadRequest | ApiErrorKind::Forbidden);
                    ::tracing::warn!(
                        room_id = %room_id,
                        user_id = %user_id,
                        destination = %destination,
                        retryable = retryable,
                        error = %err,
                        "Federation leave failed"
                    );
                    last_error = Some(err);
                    if !retryable {
                        break;
                    }
                }
            }
        }
        Err(last_error.unwrap_or_else(|| {
            ApiError::bad_request(format!(
                "Cannot leave remote room {room_id}: no resident server known and this server does not host it"
            ))
        }))
    }

    /// Forward-secrecy helper: when a member leaves an encrypted room, mark
    /// the room's megolm session for rotation so the departed member cannot
    /// decrypt future messages.
    ///
    /// This is called automatically by [`leave_room`](Self::leave_room) for
    /// client-initiated leaves, and should also be called by federation
    /// `send_leave` / `send_leave_v2` handlers when a remote user leaves a
    /// locally-hosted encrypted room.
    ///
    /// No-op for unencrypted rooms or when key rotation storage is not
    /// configured.
    ///
    /// SECURITY: If `get_state_events_by_type` fails, we conservatively
    /// proceed with key rotation to avoid leaving encrypted room keys
    /// in an undefined state. A failure to fetch encryption state should
    /// not silently skip the security-critical rotation path — we attempt
    /// key rotation regardless and log the warning.
    pub async fn trigger_key_rotation_on_leave(&self, room_id: &str, user_id: &str) {
        if let Some(key_rotation_storage) = &self.key_rotation_storage {
            // SECURITY: On error, still attempt key rotation (might be encrypted).
            // A failed check should not skip key rotation for encrypted rooms.
            let encryption_state = match self.get_state_events_by_type(room_id, "m.room.encryption").await {
                Ok(events) => events,
                Err(e) => {
                    ::tracing::warn!(
                        room_id = %room_id,
                        user_id = %user_id,
                        error = %e,
                        "Failed to fetch encryption state for key rotation on leave"
                    );
                    // Proceed with key rotation attempt anyway (conservative)
                    if let Err(e) = key_rotation_storage.mark_key_rotation_needed(room_id, user_id).await {
                        ::tracing::warn!(
                            room_id = %room_id,
                            user_id = %user_id,
                            error = %e,
                            "Failed to mark key rotation needed after leave of encrypted room"
                        );
                    }
                    return;
                }
            };
            if !encryption_state.is_empty() {
                if let Err(e) = key_rotation_storage.mark_key_rotation_needed(room_id, user_id).await {
                    ::tracing::warn!(
                        room_id = %room_id,
                        user_id = %user_id,
                        error = %e,
                        "Failed to mark key rotation needed after leave of encrypted room"
                    );
                }
            }
        }
    }

    /// See [`forget_room`].
    pub async fn forget_room(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        let membership = self
            .member_storage
            .get_room_member(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check membership", e))?;

        match membership {
            Some(member) => match member.membership.as_str() {
                "join" => {
                    return Err(ApiError::bad_request(
                        "Cannot forget a room you are still joined to. Leave the room first.".to_string(),
                    ));
                }
                "ban" => {
                    return Err(ApiError::forbidden("Cannot forget a room you have been banned from.".to_string()));
                }
                "leave" | "invite" => {
                    self.member_storage
                        .forget_member(room_id, user_id, None)
                        .await
                        .map_err(|e| ApiError::internal_with_cause("Failed to forget room", e))?;
                }
                _ => {
                    return Err(ApiError::bad_request(format!("Unknown membership state: {}", member.membership)));
                }
            },
            None => {
                return Err(ApiError::not_found("No membership record found for this room".to_string()));
            }
        }

        Ok(())
    }

    /// MSC4267: atomic leave + forget in a single DB transaction.
    ///
    /// Per the spec, when a client POSTs `/rooms/{id}/leave` with
    /// `forget: true` the server MUST run the leave and the forget in the
    /// same transaction so that no other writer can observe a "leave
    /// without forget" intermediate state. The race window in the two-step
    /// flow (where another client could re-join, or a federation leave
    /// event could land, between the leave and the forget) is closed by
    /// binding both writes to a single `BEGIN ... COMMIT` boundary.
    ///
    /// Federation leave is unaffected — it is a separate code path
    /// (`leave_room_via_federation`) and does not participate in
    /// leave+forget semantics. Clients that want to leave a remote room
    /// AND forget it locally must first leave via the remote server
    /// (which propagates the leave event back), and then call
    /// `/forget` explicitly.
    pub async fn leave_and_forget(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        // For remote rooms we still want the local forget to be atomic
        // with whatever membership state is left after the federated
        // leave — but `leave_room_via_federation` is the only path that
        // can mark the membership as 'leave' in that case. Refuse to
        // combine because the federation hop is its own transaction.
        // Locality is an ownership question, not an id-parsing one (G-21).
        if let RoomLocality::Remote { .. } = self.room_locality(room_id).await? {
            return Err(ApiError::bad_request(
                "MSC4267 leave+forget is only valid for local rooms. Leave the remote room first, then call /forget."
                    .to_string(),
            ));
        }

        // Pre-flight: reject a 'Leave' transition the shared rulebook forbids
        // (matches leave_room's guard). `existing_member` is reused below for
        // the member-count delta.
        let existing_member = self
            .member_storage
            .get_room_member(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check membership before leave+forget", e))?;
        let (from, target_is_banned) = self.resolve_membership_from(room_id, user_id).await?;
        let ctx = TransitionCtx::state_only(JoinRule::Invite, /* actor_is_target */ true, target_is_banned, false);
        is_legal(from, Membership::Leave, &ctx)?;

        // MSC4267 atomic path. We need a DB pool; if the service was built
        // without one (test_mocks), fall back to the non-atomic two-call
        // path so existing tests keep working.
        let Some(pool) = self.db_pool.as_ref() else {
            // Fallback: best-effort non-atomic leave+forget for environments
            // without a real DB pool (e.g. in-memory mocks).
            self.leave_room(room_id, user_id).await?;
            // forget_room itself does get_room_member + forget_member; if the
            // member was 'join' it would have been downgraded to 'leave' by
            // leave_room above so the forget is now legal.
            self.forget_room(room_id, user_id).await?;
            return Ok(());
        };

        // Third-party event admission (Synapse `check_event_allowed`), consulted
        // *before* the transaction's membership state change so a refusal leaves
        // no residue. (The pool-less fallback above delegates to `leave_room`,
        // which consults the gate itself.)
        let event_id = generate_event_id(&self.server_name);
        let leave_content = self
            .admit_membership_event(room_id, &event_id, user_id, user_id, json!({ "membership": "leave" }), true)
            .await?;

        let mut tx = pool
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to begin leave+forget transaction", e))?;

        // Step 1 (in tx): mark membership 'leave' and zero the
        // member count delta.
        self.member_storage
            .remove_member(room_id, user_id, Some(&mut tx))
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to leave room (in transaction)", e))?;

        if existing_member.as_ref().is_some_and(|member| member.membership == "join") {
            self.room_storage
                .decrement_member_count(room_id, Some(&mut tx))
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to update member count (in transaction)", e))?;
        }

        // Step 2 (in tx): mark membership 'forget' so the user no
        // longer sees the room in their list. Combined with step 1
        // this means the room is gone in a single COMMIT — no other
        // client can observe the intermediate 'leave' state.
        self.member_storage
            .forget_member(room_id, user_id, Some(&mut tx))
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to forget room (in transaction)", e))?;

        // I-01: remove the summary projection inside the same transaction.
        self.remove_summary_member_projection(room_id, user_id, Some(&mut tx)).await?;

        // BUS-03: the authoritative leave event joins the same transaction, so
        // a failure to persist it rolls the membership change back instead of
        // leaving a forgotten member with no `m.room.member` event.
        let leave_event = self
            .event_writer
            .create_event(
                CreateEventParams {
                    event_id,
                    room_id: room_id.to_string(),
                    user_id: user_id.to_string(),
                    event_type: "m.room.member".to_string(),
                    content: leave_content,
                    state_key: Some(user_id.to_string()),
                    origin_server_ts: current_timestamp_millis(),
                    redacts: None,
                },
                Some(&mut tx),
            )
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to record m.room.member leave event", e))?;

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit leave+forget transaction", e))?;

        // Best-effort post-commit work — same as leave_room. Failures
        // here are logged but not surfaced to the client; the
        // authoritative state is in the DB.
        self.event_writer.on_event_committed(&leave_event).await;

        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;

        // P0-2: fold the committed leave into the room's resolved-state record.
        self.project_member_state(room_id, &leave_event.event_id, user_id).await;

        if let Err(e) = self.sign_and_broadcast_event(&leave_event).await {
            ::tracing::warn!(
                room_id = %room_id,
                user_id = %user_id,
                error = %e,
                "Failed to sign and broadcast leave event (leave+forget path)"
            );
        }

        // Forward secrecy: rotate the room's megolm session so the
        // departed user cannot decrypt future messages.
        self.trigger_key_rotation_on_leave(room_id, user_id).await;

        ::tracing::info!(
            target: "security_audit",
            room_id = %room_id,
            user_id = %user_id,
            "MSC4267 leave+forget completed in single transaction"
        );

        Ok(())
    }

    /// I-01: remove the `room_summary_members` projection for a user who is
    /// leaving the room. Uses the caller's transaction when one exists so the
    /// projection disappears atomically with the membership row; falls back to
    /// a best-effort delete for pool-less test setups.
    pub(crate) async fn remove_summary_member_projection(
        &self,
        room_id: &str,
        user_id: &str,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> ApiResult<()> {
        match tx {
            Some(tx) => self
                .room_summary_service
                .remove_member_in_tx(room_id, user_id, tx)
                .await
                .map_err(|e| ApiError::internal_with_context("Failed to remove room summary on leave", &e)),
            None => {
                if let Err(e) = self.room_summary_service.remove_member(room_id, user_id).await {
                    ::tracing::warn!(
                        room_id = %room_id,
                        user_id = %user_id,
                        error = %e,
                        "Failed to remove room summary member on leave (no shared tx — best effort)"
                    );
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "actions_db_tests.rs"]
mod db_tests;
