//! Outbound federation join flow: make_join → sign → send_join → persist state.
//!
//! 从 [`federation`](super::federation) 抽出（体积门禁：单文件行数上限）。这些方法
//! 仍由 [`MembershipService`] 在同一个 impl 上提供，调用方无需改动；拆分只按语义段
//! 移动代码，事件顺序与错误处理逐行保持原样。

use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::error::{ApiError, ApiResult};
use synapse_common::generate_event_id;
use synapse_federation::signing::sign_and_hash_event;
use synapse_storage::CreateEventParams;

use super::federation::ensure_template_origin;
use super::service::MembershipService;

impl MembershipService {
    // =========================================================================
    // Outbound federation join
    // =========================================================================

    /// Join a room on a remote homeserver via the make_join / send_join flow.
    ///
    /// 1. Call `make_join` on `destination` to get a template PDU.
    /// 2. Sign the template PDU locally.
    /// 3. Call `send_join` on `destination` with the signed PDU.
    /// 4. Create the room locally if it doesn't exist.
    /// 5. Persist the returned state events and auth chain.
    /// 6. Add the user as a joined member.
    pub async fn join_room_via_federation(&self, destination: &str, room_id: &str, user_id: &str) -> ApiResult<()> {
        self.join_room_via_federation_with_reason(destination, room_id, user_id, None, None).await
    }

    /// [`join_room_via_federation`](Self::join_room_via_federation) plus the
    /// optional client-supplied `reason` and `third_party_signed` object.
    ///
    /// Both must be written into the make_join template **before** signing:
    /// `content` is part of the signed bytes, so adding them after
    /// `sign_and_hash_event` would invalidate our own signature.
    pub async fn join_room_via_federation_with_reason(
        &self,
        destination: &str,
        room_id: &str,
        user_id: &str,
        reason: Option<&str>,
        third_party_signed: Option<&Value>,
    ) -> ApiResult<()> {
        ::tracing::info!(
            destination = %destination,
            room_id = %room_id,
            user_id = %user_id,
            "Joining room via federation"
        );

        // B-3: refuse locally-blocked users before contacting the remote server.
        self.invite_policy_gate.check_join_allowed(room_id, user_id).await?;

        // Check room ACL before contacting the remote server
        self.check_outbound_server_acl(room_id, destination).await?;

        let federation_client = self.require_federation_client()?;

        // 1. make_join: get the template event from the remote server.
        let make_join_response = federation_client.make_join(destination, room_id, user_id).await.map_err(|e| {
            ::tracing::warn!(error = %e, destination = %destination, "make_join failed");
            ApiError::bad_request(format!("Remote server rejected make_join: {e}"))
        })?;

        // The signature material is room-version dependent (redaction differs
        // per version), so a response that does not state the room version
        // cannot be signed. Never guess one — the former hard-coded "10"
        // fallback silently mis-signed every non-v10 room.
        let Some(room_version) = make_join_response.room_version else {
            ::tracing::warn!(
                room_id = %room_id,
                destination = %destination,
                "make_join response did not state a room version; refusing to sign the template"
            );
            return Err(ApiError::bad_request("Remote make_join response did not state a room version".to_string()));
        };
        let mut event_template = make_join_response.event;

        // Spec PR #2284 / Synapse #20189: never sign an unvalidated template.
        // A malicious resident server could otherwise have us sign a
        // `membership: ban` (or a different sender/state_key).
        synapse_federation::make_response_validation::validate_make_membership_template(
            &event_template,
            room_id,
            user_id,
            "join",
        )
        .map_err(|e| {
            ::tracing::warn!(error = %e, room_id = %room_id, destination = %destination, "make_join template rejected");
            ApiError::bad_request(format!("Remote make_join response is malformed: {e}"))
        })?;

        // `origin` is part of the signed bytes and must be this (signing)
        // server, not the remote resident server — see `ensure_template_origin`.
        ensure_template_origin(&mut event_template, &self.server_name, "make_join");

        // The template must carry `room_id` (part of the signed bytes) before
        // signing. Some resident servers omit it and expect the joining server
        // to add it (see `validate_make_membership_template`); fill `room_id`
        // and `origin_server_ts` defensively here so the signed PDU is complete.
        if let Some(obj) = event_template.as_object_mut() {
            obj.entry("room_id").or_insert_with(|| Value::String(room_id.to_string()));
            obj.entry("origin_server_ts").or_insert_with(|| json!(current_timestamp_millis()));
        }

        // The client's optional join `reason` / `third_party_signed` belong to
        // `content`, which is covered by the event signature ⇒ apply them
        // before signing.
        if reason.map(str::trim).filter(|reason| !reason.is_empty()).is_some() || third_party_signed.is_some() {
            let content = event_template
                .as_object_mut()
                .and_then(|obj| obj.get_mut("content"))
                .and_then(Value::as_object_mut)
                .ok_or_else(|| ApiError::bad_request("make_join template has no event content".to_string()))?;
            if let Some(reason) = reason.map(str::trim).filter(|reason| !reason.is_empty()) {
                content.insert("reason".to_string(), Value::String(reason.to_string()));
            }
            if let Some(third_party_signed) = third_party_signed {
                content.insert("third_party_signed".to_string(), third_party_signed.clone());
            }
        }

        // 2. Sign the template event locally.
        let signing_key = self.require_signing_key().await?;
        sign_and_hash_event(
            &room_version,
            &self.server_name,
            &signing_key.key_id,
            &signing_key.secret_key,
            &mut event_template,
        )
        .map_err(|e| ApiError::internal_with_cause("Failed to sign join event", std::io::Error::other(e)))?;

        // Derive the event identity **after** signing. For v3+ rooms the ID is
        // the reference hash (which must not include `event_id`, so it is
        // computed before the field is inserted); v1/v2 keep a server-assigned
        // or template-provided ID. The send_join body must carry `event_id`
        // matching the request path, so it is written back into the event here.
        let event_id = if synapse_common::event_id::uses_reference_hash_event_id(&room_version) {
            synapse_common::event_id::compute_event_id(&room_version, &event_template)
                .map_err(|e| ApiError::internal_with_cause("Failed to compute join event id", e))?
        } else {
            event_template
                .get("event_id")
                .and_then(|v| v.as_str())
                .map_or_else(|| generate_event_id(&self.server_name), |s| s.to_string())
        };
        if let Some(obj) = event_template.as_object_mut() {
            obj.insert("event_id".to_string(), Value::String(event_id.clone()));
        }

        // 3. send_join: send the signed event to the remote server.
        let mut send_join_response =
            federation_client.send_join(destination, room_id, &event_id, &event_template).await.map_err(|e| {
                ::tracing::warn!(error = %e, destination = %destination, "send_join failed");
                ApiError::bad_request(format!("Remote server rejected send_join: {e}"))
            })?;

        // 4. Create the room locally if it doesn't exist.
        self.ensure_local_room_for_join(room_id, user_id, &room_version, &send_join_response.state).await?;

        // 5. Persist the returned state events and auth chain, then maintain the
        //    room's resolved-state record for the batch that was committed.
        //
        //    Persist in topological order (parents before children): `depth` is
        //    strictly greater than every parent's, so an ascending `depth` sort
        //    is a valid topological order for later graph reads.
        send_join_response.state.sort_by_key(|event| event.get("depth").and_then(Value::as_i64).unwrap_or(0));

        let persisted_event_ids =
            self.persist_federated_join_state(room_id, &room_version, &send_join_response.state).await?;

        // 6. Persist the join event (when the resident server's state batch did
        //    not already include it) and claim membership only once the event
        //    graph is durable.
        self.finalize_federated_join(
            room_id,
            user_id,
            &event_template,
            &event_id,
            &persisted_event_ids,
            &send_join_response.state,
        )
        .await
    }

    /// Create the local `rooms` row for a federated room we are joining, deriving
    /// its join rule and visibility from the resident server's state.
    async fn ensure_local_room_for_join(
        &self,
        room_id: &str,
        user_id: &str,
        room_version: &str,
        state: &[Value],
    ) -> ApiResult<()> {
        let room_exists = self
            .room_storage
            .room_exists(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check room existence", e))?;
        if room_exists {
            return Ok(());
        }

        // Derive join_rule and visibility from the returned state events.
        let join_rule = state
            .iter()
            .find(|e| {
                e.get("type").and_then(|v| v.as_str()) == Some("m.room.join_rules")
                    && e.get("state_key").and_then(|v| v.as_str()) == Some("")
            })
            .and_then(|e| e.get("content"))
            .and_then(|c| c.get("join_rule"))
            .and_then(|v| v.as_str())
            .unwrap_or("invite")
            .to_string();

        let is_public = join_rule == "public";

        self.room_storage
            .create_room(room_id, user_id, &join_rule, room_version, is_public)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create federated room", e))?;

        ::tracing::info!(
            room_id = %room_id,
            room_version = %room_version,
            join_rule = %join_rule,
            "Created local record for federated room"
        );
        Ok(())
    }

    /// Persist the state events returned by `send_join` and maintain the room's
    /// resolved-state record for the batch.
    ///
    /// All state events share **one** transaction (P1b) so a failure anywhere in
    /// the batch leaves nothing half-written; the resolved-state record is
    /// maintained after the commit because its DAG walk must see committed rows.
    ///
    /// Returns the ids that were persisted (callers use this to avoid writing the
    /// join event twice).
    async fn persist_federated_join_state(
        &self,
        room_id: &str,
        room_version: &str,
        state: &[Value],
    ) -> ApiResult<std::collections::HashSet<String>> {
        // We use create_event_with_graph so that prev_events/auth_events are persisted.
        let mut persisted_event_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        // The state events this batch commits, in write order: their resolved-state
        // record is maintained after the transaction commits, because the DAG walk
        // must see committed rows.
        let mut committed_state_events: Vec<(String, String, String)> = Vec::new();

        let mut tx = if let Some(ref pool) = self.db_pool {
            Some(
                pool.begin()
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to begin transaction for federation join", e))?,
            )
        } else {
            None
        };

        for state_event in state {
            // v3+ PDUs do not carry `event_id` (spec room v3 "Event format");
            // derive it from the reference hash. v1/v2 (and peers that still
            // emit the legacy field) carry it directly.
            let event_id = match state_event.get("event_id").and_then(Value::as_str) {
                Some(id) => id.to_string(),
                None => match synapse_common::event_id::compute_event_id(room_version, state_event) {
                    Ok(id) => id,
                    Err(error) => {
                        ::tracing::warn!(error = %error, "Failed to derive federated state event id during join");
                        return Err(ApiError::internal_with_cause(
                            "Failed to derive federated state event id during join",
                            error,
                        ));
                    }
                },
            };
            if persisted_event_ids.contains(&event_id) {
                continue;
            }
            persisted_event_ids.insert(event_id.clone());

            let prev_events: Vec<String> = state_event
                .get("prev_events")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|e| {
                            e.as_array()
                                .and_then(|inner| inner.first())
                                .and_then(|id| id.as_str())
                                .map(|s| s.to_string())
                                .or_else(|| e.as_str().map(|s| s.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();

            let auth_events: Vec<String> = state_event
                .get("auth_events")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|e| {
                            e.as_array()
                                .and_then(|inner| inner.first())
                                .and_then(|id| id.as_str())
                                .map(|s| s.to_string())
                                .or_else(|| e.as_str().map(|s| s.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();

            let depth = state_event.get("depth").and_then(|v| v.as_i64()).unwrap_or(0);

            let event_type = state_event.get("type").and_then(|v| v.as_str()).unwrap_or("m.unknown").to_string();

            let sender = state_event.get("sender").and_then(|v| v.as_str()).unwrap_or("").to_string();

            let content = state_event.get("content").cloned().unwrap_or(Value::Object(serde_json::Map::new()));

            let state_key = state_event.get("state_key").and_then(|v| v.as_str()).map(|s| s.to_string());

            let origin_server_ts =
                state_event.get("origin_server_ts").and_then(|v| v.as_i64()).unwrap_or_else(current_timestamp_millis);

            let redacts = state_event.get("redacts").and_then(|v| v.as_str()).map(|s| s.to_string());

            // Fail closed: dropping `tx` without committing rolls back the
            // state events written so far, and membership is never claimed,
            // so a persistence failure cannot leave the local event graph
            // out of sync with the membership tables (B10c).
            if let Some(state_key) = state_key.as_deref() {
                committed_state_events.push((event_id.clone(), event_type.clone(), state_key.to_string()));
            }

            let mut state_params = CreateEventParams {
                event_id: event_id.clone(),
                room_id: room_id.to_string(),
                user_id: sender,
                event_type,
                content,
                state_key,
                origin_server_ts,
                redacts,
            };

            // Third-party event admission (Synapse `check_event_allowed`) for the
            // inbound federated state. The PDU is origin-signed, so a rule may
            // refuse it but must not rewrite it. A refusal returns before the
            // commit below, rolling the shared transaction back (fail closed).
            crate::module_service::consult_event_admission(
                self.event_admission_gate.as_ref(),
                self.event_reader.as_ref(),
                &mut state_params,
                false,
            )
            .await?;

            if let Err(e) = self
                .event_writer
                .create_event_with_graph(
                    state_params,
                    &prev_events,
                    &auth_events,
                    depth,
                    tx.as_mut(), // P1b: share the transaction across all state events
                )
                .await
            {
                ::tracing::warn!(
                    event_id = %event_id,
                    error = %e,
                    "Failed to persist federated state event during join"
                );
                return Err(ApiError::internal_with_cause("Failed to persist federated state event during join", e));
            }
        }

        // P1b: Commit the single transaction after all state events are persisted.
        if let Some(tx) = tx {
            tx.commit()
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to commit federation join transaction", e))?;
        }

        // Maintain the room's resolved-state record for the state events this batch
        // just committed (MSC4297 v2.1, F-1). This is the second state-write seam:
        // unlike `MessagingService::create_event_with_graph` these events share one
        // transaction, so the record is maintained here, after the commit, rather
        // than per event. Best-effort — the events are already durable, so a failure
        // degrades to the event-log derivation.
        if !committed_state_events.is_empty() {
            let state_groups = synapse_storage::state_groups::StateGroupStorage::new(self.event_writer.pool());
            let record = crate::room::state_record::StateRecord {
                event_reader: self.event_reader.as_ref(),
                room_storage: self.room_storage.as_ref(),
                state_groups: &state_groups,
                resolution_cache: &self.resolution_cache,
            };
            for (committed_event_id, event_type, state_key) in &committed_state_events {
                if let Err(error) = record.after_state_event(room_id, committed_event_id, event_type, state_key).await {
                    ::tracing::warn!(
                        error = %error,
                        room_id = %room_id,
                        event_id = %committed_event_id,
                        "Failed to maintain the resolved-state record for a federated-join state event"
                    );
                }
            }
        }

        // Invalidate room-state cache after persisting federated state events.
        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;

        Ok(persisted_event_ids)
    }

    /// Persist the join event itself (when the resident server's state batch did
    /// not include it), then claim membership, backfill the resident members, and
    /// materialise the room summary.
    async fn finalize_federated_join(
        &self,
        room_id: &str,
        user_id: &str,
        event_template: &Value,
        event_id: &str,
        persisted_event_ids: &std::collections::HashSet<String>,
        state: &[Value],
    ) -> ApiResult<()> {
        // Persist the join event itself **before** claiming membership, so that a
        // persistence failure cannot leave membership tables (or the member
        // count) claiming a join the event graph does not contain (B10c).
        // The join event is normally already part of the resident server's
        // returned `state` (persisted by the caller), so only persist it here when
        // that state did not include it — persisting it twice would violate the
        // `events` primary key.
        let join_event_id = event_template.get("event_id").and_then(|v| v.as_str()).unwrap_or(event_id).to_string();

        if !persisted_event_ids.contains(&join_event_id) {
            let join_sender = event_template.get("sender").and_then(|v| v.as_str()).unwrap_or(user_id).to_string();

            let join_content = event_template.get("content").cloned().unwrap_or(json!({ "membership": "join" }));

            let join_ts = event_template
                .get("origin_server_ts")
                .and_then(|v| v.as_i64())
                .unwrap_or_else(current_timestamp_millis);

            let mut join_params = CreateEventParams {
                event_id: join_event_id.clone(),
                room_id: room_id.to_string(),
                user_id: join_sender,
                event_type: "m.room.member".to_string(),
                content: join_content,
                state_key: Some(user_id.to_string()),
                origin_server_ts: join_ts,
                redacts: None,
            };

            // Third-party event admission for the join event persisted from the
            // resident server's template. Remote-sourced, so a rule may refuse
            // but must not rewrite it. A refusal returns before `add_member`
            // below, so membership is never claimed for a refused join.
            crate::module_service::consult_event_admission(
                self.event_admission_gate.as_ref(),
                self.event_reader.as_ref(),
                &mut join_params,
                false,
            )
            .await?;

            if let Err(e) = self.event_writer.create_event(join_params, None).await {
                ::tracing::warn!(error = %e, "Failed to persist join event after federation join");
                return Err(ApiError::internal_with_cause("Failed to persist join event after federation join", e));
            }

            // P0-2: the join event was not part of the resident server's state
            // batch, so fold it into the resolved-state record here.
            self.project_member_state(room_id, &join_event_id, user_id).await;
        }

        // Invalidate room-state cache after membership state change.
        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;

        // Claim membership only once the event graph is durable.
        self.member_storage
            .add_member(room_id, user_id, "join", None, None, None, None)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to add member after federation join", e))?;

        // Backfill the resident members from the returned state so the
        // inbound-transaction origin check (`validate_federation_origin_in_room`)
        // accepts events from their servers. Only the joining user's membership
        // is claimed above; without these rows the resident server(s) appear to
        // have no joined members locally and every later transaction is dropped.
        for state_event in state {
            let is_join_member = state_event.get("type").and_then(Value::as_str) == Some("m.room.member")
                && state_event.get("content").and_then(|c| c.get("membership")).and_then(Value::as_str) == Some("join");
            if !is_join_member {
                continue;
            }
            let Some(member_id) = state_event.get("state_key").and_then(Value::as_str) else {
                continue;
            };
            if member_id == user_id {
                continue;
            }
            if let Err(e) = self.user_storage.ensure_remote_user(member_id).await {
                ::tracing::warn!(error = %e, user_id = member_id, "Failed to ensure remote member user during join");
                continue;
            }
            // Best-effort: a duplicate (already a member) is not fatal.
            if let Err(e) = self.member_storage.add_member(room_id, member_id, "join", None, None, None, None).await {
                ::tracing::warn!(error = %e, user_id = member_id, "Failed to backfill remote member during join");
            }
        }

        self.room_storage
            .increment_member_count(room_id, None)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update member count after federation join", e))?;

        // Materialise the room summary from the room we just joined. The state events
        // above were persisted with `should_update_summary = false` (they share one
        // transaction), so nothing has projected name/topic/heroes into `room_summaries`
        // yet. Without this the room becomes visible in the user's room list only once
        // the queued join event is processed, and even then without its name.
        // Best-effort: the membership itself is already durable.
        if let Err(error) = self.room_summary_service.sync_from_room(room_id).await {
            ::tracing::warn!(
                error = %error,
                room_id = %room_id,
                "Failed to materialize room summary after federation join"
            );
        }

        Ok(())
    }
}
