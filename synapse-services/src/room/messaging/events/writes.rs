use crate::common::error::{ApiError, ApiResult};
use crate::room::state::auth_events::{select_auth_events, AuthStateSnapshot};
use synapse_storage::CreateEventParams;

use super::*;

use crate::room::messaging::service::MessagingService;

impl MessagingService {
    /// Consult the third-party event admission gate before persisting an event.
    ///
    /// Two callers, deliberately different: [`Self::create_event`] is the local
    /// write path, where a rule may *rewrite* the content (`allow_modification`);
    /// [`Self::create_event_with_graph`] carries an **inbound federated** PDU
    /// whose bytes the origin server already signed and hashed, so a rewrite
    /// there would be meaningless — only refusal is honoured.
    ///
    /// A server with no rules registered takes the `has_event_rules` fast path
    /// and never reads room state.
    async fn apply_event_admission_gate(
        &self,
        params: &mut CreateEventParams,
        allow_modification: bool,
    ) -> ApiResult<()> {
        crate::module_service::consult_event_admission(
            self.event_admission_gate.as_ref(),
            self.event_reader.as_ref(),
            params,
            allow_modification,
        )
        .await
    }

    /// See [`create_event`].
    pub async fn create_event(
        &self,
        mut params: CreateEventParams,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> ApiResult<synapse_storage::RoomEvent> {
        let room_id = params.room_id.clone();
        let event_type = params.event_type.clone();
        let state_key = params.state_key.clone();
        let should_update_summary = tx.is_none();

        // Admission runs on the client-supplied content, *before* the redaction
        // normalisation below rewrites `content` for the room version. A rule
        // must see what the client asked to send; the persistence invariant stays
        // ours to enforce and cannot be overridden by a module.
        self.apply_event_admission_gate(&mut params, true).await?;
        self.normalize_redaction_placement(&mut params).await?;

        // Check room version for v12+ PDU graph fields support
        let room_version = self
            .room_storage
            .get_room_version_only(&params.room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read room version", e))?;

        let event = self.persist_event(params, room_version, &room_id, &event_type, state_key.as_deref(), tx).await?;

        self.run_post_create_side_effects(&room_id, &event_type, state_key.as_deref(), &event, should_update_summary)
            .await;

        Ok(event)
    }

    /// Move the redaction target to `content.redacts` (v11+) or strip it
    /// (v1-v10).
    ///
    /// Redaction format depends on the room version: v11+ (MSC2174/MSC3820)
    /// carries the target in `content.redacts`, v1-v10 uses the top-level
    /// `redacts` PDU field. Handling it here — the single write entry point —
    /// covers every creator (client redactions, burn-after-read, admin).
    async fn normalize_redaction_placement(&self, params: &mut CreateEventParams) -> ApiResult<()> {
        if params.event_type != "m.room.redaction" {
            return Ok(());
        }
        if let Some(target) = params.redacts.clone() {
            let room_version = self
                .room_storage
                .get_room_version_only(&params.room_id)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to read room version", e))?;
            if let Some(version) = room_version {
                if let Some(object) = params.content.as_object_mut() {
                    if synapse_common::redaction::redacts_in_content(&version) {
                        object.insert("redacts".to_string(), serde_json::Value::String(target));
                    } else {
                        object.remove("redacts");
                    }
                }
            }
        }
        Ok(())
    }

    /// Persist the event row, embedding full PDU graph fields for every known
    /// room version and failing closed for unknown/unparsable versions.
    async fn persist_event(
        &self,
        params: CreateEventParams,
        room_version: Option<String>,
        room_id: &str,
        event_type: &str,
        state_key: Option<&str>,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> ApiResult<synapse_storage::RoomEvent> {
        match room_version.as_deref() {
            // Every *known* room version takes the same graph-aware write:
            // `depth` / `prev_events` are DAG properties rather than version
            // features, and `select_auth_events` is itself version-aware. v12 is
            // not special — it was merely the first version wired to the graph
            // write. The former separate "v11 or earlier" branch was the U-13-R9
            // defect: it called `EventWriter::create_event`, whose INSERT has no
            // graph columns, so those rows landed with SQL `NULL` and
            // `synapse-web/.../federation/pdu.rs::state_pdu` classified them as
            // `MissingGraphMetadata` and refused to sign them.
            //
            // The version test is numeric (`"2" >= "12"` is true
            // lexicographically) and a version that does not parse fails closed
            // into the branch below rather than being granted newer behaviour.
            Some(room_version_str) if synapse_common::room_versions::room_version_at_least(room_version_str, 1) => {
                // 1. Get current room state (for auth_events construction)
                let state_events = self
                    .event_reader
                    .get_state_events(room_id)
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to get room state", e))?;

                let auth_state = AuthStateSnapshot::from_state_events(&state_events);

                // 2. Get forward extremities (prev_events)
                let prev_events = self
                    .event_reader
                    .get_forward_extremities_in_room(room_id, 10)
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to get forward extremities", e))?;

                // 3. Calculate depth
                let depth = self
                    .event_reader
                    .calculate_event_depth(room_id, &prev_events)
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Failed to calculate event depth", e))?;

                // 4. Select auth_events per the spec's "Auth events selection"
                let auth_events = select_auth_events(
                    room_version_str,
                    &auth_state,
                    event_type,
                    state_key,
                    &params.user_id,
                    &params.content,
                );

                // 5. Create event with full PDU graph fields
                self.event_writer
                    .create_event_with_pdu(
                        params,
                        synapse_storage::event::PduGraphFields {
                            depth: Some(depth),
                            prev_events: Some(prev_events),
                            auth_events: Some(auth_events),
                        },
                        tx,
                    )
                    .await
                    .map_err(|e| event_write_error("Failed to create event with graph metadata", e))
            }
            // Unknown or unparsable room version: fail closed. On the
            // auto-commit path the write-path decorator rejects the write
            // (`GraphMetadataError::UnknownRoomVersion`) instead of fabricating
            // a DAG position; a caller-managed transaction keeps the pre-existing
            // rejection semantics.
            _ => self
                .event_writer
                .create_event(params, tx)
                .await
                .map_err(|e| event_write_error("Failed to create event", e)),
        }
    }

    /// Run the post-persistence side effects of a local event write.
    ///
    /// Cache invalidation runs unconditionally for state events; the remaining
    /// effects (canonical-alias projection, room-summary queueing, appservice
    /// dispatch, federation broadcast) only fire on the auto-commit path, i.e.
    /// when `should_update_summary` is true and this service owns the event
    /// lifecycle rather than a caller-managed transaction.
    async fn run_post_create_side_effects(
        &self,
        room_id: &str,
        event_type: &str,
        state_key: Option<&str>,
        event: &synapse_storage::RoomEvent,
        should_update_summary: bool,
    ) {
        // Invalidate room-state cache when a state event is written.
        // Best-effort: failure to delete is non-fatal.
        if state_key.is_some() {
            crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;
        }

        // Maintain the room's resolved-state record (MSC4297 v2.1, F-1) for
        // **local** state writes.
        //
        // 这是本地写的唯一接缝：`create_event_with_graph` / `create_outlier_event`
        // 只覆盖联邦入站，房间创建走 `write_creation_event`（自带事务、事后播种）。
        // 漏掉这里，房间的记录会**冻结在建房播种的那一刻**，而 A1 之后当前状态读是
        // fail-closed 的 —— 读到的就是陈旧的 `m.room.history_visibility`、
        // `m.room.join_rules` 等，历史可见性判定随之失效（实测：`joined` 策略下
        // 仍能看到入群前的消息）。
        //
        // 只在 `should_update_summary`（即没有调用方自带事务）时做：记录维护要读
        // 已提交的 DAG，未提交的行看不见。Best-effort，理由同上方注释。
        if should_update_summary {
            if let Some(state_key) = state_key {
                let state_groups = synapse_storage::state_groups::StateGroupStorage::new(self.event_writer.pool());
                let record = crate::room::state_record::StateRecord {
                    event_reader: self.event_reader.as_ref(),
                    room_storage: self.room_storage.as_ref(),
                    state_groups: &state_groups,
                    resolution_cache: &self.resolution_cache,
                };
                if let Err(error) = record.after_state_event(room_id, &event.event_id, event_type, state_key).await {
                    ::tracing::warn!(
                        error = %error,
                        room_id = %room_id,
                        event_id = %event.event_id,
                        event_type = %event_type,
                        state_key = %state_key,
                        "Failed to maintain the room's resolved-state record"
                    );
                }
            }
        }

        if should_update_summary && event_type == "m.room.canonical_alias" && state_key == Some("") {
            let canonical_alias = event.content.get("alias").and_then(|value| value.as_str());
            if let Err(error) = self.room_storage.set_canonical_alias(room_id, canonical_alias).await {
                ::tracing::warn!(
                    error = %error,
                    room_id = %room_id,
                    canonical_alias = ?canonical_alias,
                    "Failed to project canonical alias onto room"
                );
            }
        }

        if should_update_summary {
            if let Err(error) =
                self.room_summary_service.queue_update(room_id, &event.event_id, event_type, state_key).await
            {
                ::tracing::warn!(
                    error = %error,
                    room_id = %room_id,
                    event_id = %event.event_id,
                    event_type = %event_type,
                    state_key = ?state_key,
                    "Failed to queue room summary update"
                );
            } else if let Err(error) = self.room_summary_service.process_pending_updates(32).await {
                ::tracing::warn!(error = %error, room_id = %room_id, batch_size = 32_u64, "Failed to process room summary updates");
            }
        }

        if should_update_summary {
            self.dispatch_appservice_event(
                &event.event_id,
                &event.room_id,
                &event.event_type,
                &event.user_id,
                &event.content,
                event.state_key.as_deref(),
            )
            .await;
        }

        // Best-effort: sign and broadcast locally-produced events to
        // federation peers.  Skipped when a transaction is provided (the
        // caller owns the event lifecycle in that case).  Failures are
        // logged inside `sign_and_broadcast_event` and do not affect the
        // local event creation.
        if should_update_summary {
            if let Err(e) = self.sign_and_broadcast_event(event).await {
                ::tracing::warn!(
                    event_id = %event.event_id,
                    room_id = %event.room_id,
                    event_type = %event.event_type,
                    error = %e,
                    "Failed to sign and broadcast event"
                );
            }
        }
    }

    /// Like `create_event` but also persists the PDU's DAG metadata
    /// (`prev_events`, `auth_events`, `depth`) and populates `event_edges`.
    /// Used by the inbound federation transaction handler so that
    /// `/get_missing_events` can walk the DAG and outbound backfill has the
    /// graph data it needs.
    pub async fn create_event_with_graph(
        &self,
        mut params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> ApiResult<synapse_storage::RoomEvent> {
        let room_id = params.room_id.clone();
        let event_id = params.event_id.clone();
        let event_type = params.event_type.clone();
        let state_key = params.state_key.clone();
        let should_update_summary = tx.is_none();

        // Inbound federation: the PDU is already signed and hashed by its origin
        // server, so a rule may refuse it but must not rewrite it.
        self.apply_event_admission_gate(&mut params, false).await?;

        let event = self
            .event_writer
            .create_event_with_graph(params, prev_events, auth_events, depth, tx)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create event with graph data", e))?;

        // Invalidate room-state cache when a state event is written.
        // Best-effort: failure to delete is non-fatal.
        if state_key.is_some() {
            crate::room_state_cache::invalidate_room_state(&self.cache, &room_id).await;
        }

        // Maintain the room's resolved-state record (MSC4297 v2.1, F-1). Only
        // **committed** state events are visible to the DAG walk, so this runs
        // outside a caller-supplied transaction; writes that share one (room
        // creation, the federated-join batch) maintain the record at their own
        // commit point. Best-effort, like the signature/hash enrichment below: the
        // event is already committed, so a failure degrades to the previous
        // timestamp derivation instead of failing the write.
        if should_update_summary {
            if let Some(state_key) = state_key.as_deref() {
                let state_groups = synapse_storage::state_groups::StateGroupStorage::new(self.event_writer.pool());
                let record = crate::room::state_record::StateRecord {
                    event_reader: self.event_reader.as_ref(),
                    room_storage: self.room_storage.as_ref(),
                    state_groups: &state_groups,
                    resolution_cache: &self.resolution_cache,
                };
                if let Err(error) = record.after_state_event(&room_id, &event_id, &event_type, state_key).await {
                    ::tracing::warn!(
                        error = %error,
                        room_id = %room_id,
                        event_id = %event_id,
                        event_type = %event_type,
                        "Failed to maintain the room's resolved-state record"
                    );
                }
            }
        }

        if should_update_summary && event_type == "m.room.canonical_alias" && state_key.as_deref() == Some("") {
            let canonical_alias = event.content.get("alias").and_then(|value| value.as_str());
            if let Err(error) = self.room_storage.set_canonical_alias(&room_id, canonical_alias).await {
                ::tracing::warn!(
                    error = %error,
                    room_id = %room_id,
                    canonical_alias = ?canonical_alias,
                    "Failed to project canonical alias onto room"
                );
            }
        }

        if should_update_summary {
            if let Err(error) =
                self.room_summary_service.queue_update(&room_id, &event_id, &event_type, state_key.as_deref()).await
            {
                ::tracing::warn!(
                    error = %error,
                    room_id = %room_id,
                    event_id = %event_id,
                    event_type = %event_type,
                    state_key = ?state_key,
                    "Failed to queue room summary update"
                );
            } else if let Err(error) = self.room_summary_service.process_pending_updates(32).await {
                ::tracing::warn!(error = %error, room_id = %room_id, batch_size = 32_u64, "Failed to process room summary updates");
            }
        }

        if should_update_summary {
            self.dispatch_appservice_event(
                &event.event_id,
                &event.room_id,
                &event.event_type,
                &event.user_id,
                &event.content,
                event.state_key.as_deref(),
            )
            .await;
        }

        Ok(event)
    }

    /// Like [`Self::create_event_with_graph`] but writes **no** `event_edges`
    /// rows — for a PDU whose `prev_events` point at parents this server does not
    /// hold (see [`synapse_storage::EventStorage::create_outlier_event`]).
    ///
    /// Same post-write bookkeeping: the cache invalidation and resolved-state
    /// record maintenance run for the same reason they do on the graph path, and
    /// they are already tolerant of an unhosted room (`copy_forward` returns early
    /// when no state group exists).
    pub async fn create_outlier_event(
        &self,
        params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> ApiResult<synapse_storage::RoomEvent> {
        let room_id = params.room_id.clone();
        let event_id = params.event_id.clone();
        let event_type = params.event_type.clone();
        let state_key = params.state_key.clone();
        let should_update_summary = tx.is_none();

        let event = self
            .event_writer
            .create_outlier_event(params, prev_events, auth_events, depth, tx)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create outlier event", e))?;

        if state_key.is_some() {
            crate::room_state_cache::invalidate_room_state(&self.cache, &room_id).await;
        }

        if should_update_summary {
            if let Some(state_key) = state_key.as_deref() {
                let state_groups = synapse_storage::state_groups::StateGroupStorage::new(self.event_writer.pool());
                let record = crate::room::state_record::StateRecord {
                    event_reader: self.event_reader.as_ref(),
                    room_storage: self.room_storage.as_ref(),
                    state_groups: &state_groups,
                    resolution_cache: &self.resolution_cache,
                };
                if let Err(error) = record.after_state_event(&room_id, &event_id, &event_type, state_key).await {
                    ::tracing::warn!(
                        error = %error,
                        room_id = %room_id,
                        event_id = %event_id,
                        event_type = %event_type,
                        "Failed to maintain the room's resolved-state record"
                    );
                }
            }
        }

        if should_update_summary && event_type == "m.room.canonical_alias" && state_key.as_deref() == Some("") {
            let canonical_alias = event.content.get("alias").and_then(|value| value.as_str());
            if let Err(error) = self.room_storage.set_canonical_alias(&room_id, canonical_alias).await {
                ::tracing::warn!(
                    error = %error,
                    room_id = %room_id,
                    canonical_alias = ?canonical_alias,
                    "Failed to project canonical alias onto room"
                );
            }
        }

        if should_update_summary {
            if let Err(error) =
                self.room_summary_service.queue_update(&room_id, &event_id, &event_type, state_key.as_deref()).await
            {
                ::tracing::warn!(
                    error = %error,
                    room_id = %room_id,
                    event_id = %event_id,
                    event_type = %event_type,
                    state_key = ?state_key,
                    "Failed to queue room summary update"
                );
            } else if let Err(error) = self.room_summary_service.process_pending_updates(32).await {
                ::tracing::warn!(error = %error, room_id = %room_id, batch_size = 32_u64, "Failed to process room summary updates");
            }
        }

        if should_update_summary {
            self.dispatch_appservice_event(
                &event.event_id,
                &event.room_id,
                &event.event_type,
                &event.user_id,
                &event.content,
                event.state_key.as_deref(),
            )
            .await;
        }

        Ok(event)
    }
}
