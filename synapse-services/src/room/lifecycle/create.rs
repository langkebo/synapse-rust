//! Room creation logic extracted from `service.rs` for M-10 file size reduction.
//!
//! Contains `create_room` and small utility helpers.
//! Event creation helpers live in [`create_events`].

use super::super::service::CreateRoomConfig;
use super::super::utils::validate_room_alias_input;
use super::creation_graph::CreationGraph;
use super::service::LifecycleService;
use serde_json::json;
use std::collections::BTreeSet;
use synapse_common::room_id::room_id_from_create_event_id;
use synapse_common::room_versions::{is_supported_room_version, resolve_room_version, DEFAULT_ROOM_VERSION};
use synapse_common::{generate_room_id, ApiError, ApiResult};

impl LifecycleService {
    /// See [`create_room`].
    ///
    /// Instrumentation wrapper: the whole creation flow is timed once here and
    /// reported through `room_creation_duration_seconds` +
    /// `room_operations_total{operation="create"}`. The body lives in
    /// [`create_room_inner`] so that every early `return Err(..)` inside it is
    /// covered by a single measurement point instead of ~20 hand-placed ones.
    pub async fn create_room(&self, user_id: &str, config: CreateRoomConfig) -> ApiResult<serde_json::Value> {
        let started = std::time::Instant::now();
        let requested_version = config.room_version.clone();
        let visibility = if Self::is_public_visibility(config.visibility.as_deref()) { "public" } else { "private" };

        let result = self.create_room_inner(user_id, config).await;

        if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
            metrics.record_room_creation(started.elapsed().as_secs_f64());
            metrics.record_room_operation("create", started.elapsed().as_secs_f64(), result.is_ok());
            let (outcome, error_type) = match &result {
                Ok(_) => ("success", "none"),
                Err(e) => (
                    if e.kind == synapse_common::ApiErrorKind::Forbidden { "forbidden" } else { "error" },
                    e.code_str(),
                ),
            };
            // B8: `requested_version` is user-controlled (`config.room_version` comes straight
            // from the request body) and is emitted as a Prometheus label value. Left unvalidated
            // it would let a caller mint unbounded distinct series and blow up metric cardinality,
            // so the label is restricted to the known room-version enumeration and every other
            // value is folded into `unknown`.
            let room_version_label = match requested_version.as_deref() {
                Some(version) if is_supported_room_version(version) => version,
                Some(_) => "unknown",
                None => DEFAULT_ROOM_VERSION,
            };
            metrics.record_room_operation_labeled("create", outcome, room_version_label, visibility, error_type);
        }

        result
    }

    /// Body of [`create_room`]; see that method's documentation.
    ///
    /// Three semantic stages, each in its own helper: everything resolved before
    /// the transaction ([`Self::prepare_room_creation`]), the initial state
    /// written inside it ([`Self::write_creation_events`]), and the best-effort
    /// bookkeeping after the commit ([`Self::finalize_room_creation`]).
    async fn create_room_inner(&self, user_id: &str, config: CreateRoomConfig) -> ApiResult<serde_json::Value> {
        let prep = self.prepare_room_creation(user_id, &config).await?;
        let room_id = prep.room_id.clone();

        let mut tx = self
            .room_storage
            .pool()
            .begin()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to start transaction", e))?;

        let result = self
            .create_room_in_db(&room_id, user_id, prep.join_rule, prep.is_public, prep.room_version, Some(&mut tx))
            .await;
        if let Err(e) = &result {
            ::tracing::error!(
                room_id = %room_id,
                user_id = %user_id,
                join_rule = %prep.join_rule,
                is_public = prep.is_public,
                room_version = %prep.room_version,
                error = %e,
                "create_room_in_db failed"
            );
            drop(tx.rollback().await);
            return Err(ApiError::internal_with_context("Failed to create room", e));
        }

        // The creation events below are emitted in one linear order inside this
        // transaction. The write-path decorator cannot resolve their DAG metadata
        // (transactional reads cannot see uncommitted rows), so the sequence is
        // tracked here — see `creation_graph`.
        let mut graph = CreationGraph::new(prep.room_version);

        let join_rule = match self.write_creation_events(prep, user_id, &config, &mut graph, &mut tx).await {
            Ok(join_rule) => join_rule,
            Err(e) => {
                drop(tx.rollback().await);
                return Err(e);
            }
        };

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit transaction", e))?;

        self.finalize_room_creation(&room_id, user_id, &config, &join_rule).await
    }

    /// Stage 1 of [`Self::create_room_inner`]: validate the request, derive the
    /// room identity (MSC4291), and consult the policy server — all **before**
    /// the transaction opens.
    async fn prepare_room_creation(&self, user_id: &str, config: &CreateRoomConfig) -> ApiResult<RoomCreationPrep> {
        if let Some(alias) = &config.room_alias_name {
            if let Err(e) = self.validator.validate_username(alias) {
                return Err(e.into());
            }
        }

        let mut join_rule = Self::determine_join_rule(config.preset.as_deref());
        let is_public = Self::is_public_visibility(config.visibility.as_deref());

        if is_public && join_rule != "public" {
            join_rule = "public";
        }

        // Handle trusted_private_chat preset
        let is_trusted_private = config.preset.as_deref() == Some("trusted_private_chat");
        if is_trusted_private {
            join_rule = "invite";
        }

        let room_version = resolve_room_version(config.room_version.as_deref()).ok_or_else(|| {
            ApiError::unsupported_room_version(format!(
                "Unsupported room version: {}",
                config.room_version.as_deref().unwrap_or(DEFAULT_ROOM_VERSION)
            ))
        })?;

        // MSC4291 (room v12+): the room id **is** the create event's id with the
        // sigil swapped, so it cannot be chosen before the create event exists.
        // Mint the create event's content here, derive its one and only id from
        // the content, and take the room id from it. The hash must not depend on
        // the room id or the derivation would be circular: `build_pdu` therefore
        // omits `room_id` for a v12+ create event (D-6), and the placeholder
        // passed below never reaches the hash.
        // ⚠️ C88：这里必须用**严格递增**的毫秒时钟，不能用 `current_timestamp_millis()`。
        // v12 的 room_id 由 create 事件的 reference hash 决定（MSC4291），而
        // `origin_server_ts` 参与该哈希；`build_create_event_content` 对"同 body 的请求"
        // 产生**完全相同**的内容 ⇒ 同一毫秒内并发的 createRoom（负载测试的常态）会派生出
        // **同一个** room_id，撞 `rooms` 主键（Phase 3 负载测试实测）。严格递增的时钟让每个
        // create 事件拿到不同的 `origin_server_ts`，派生因此天然唯一；跨进程（多 worker）不保证
        // 唯一，那一层由 `rooms` 插入的 `ON CONFLICT (room_id) DO NOTHING` 检出并转成显式 409
        // （见 `create_room_in_db` 的错误分类）。
        let now = synapse_common::current_timestamp_millis_monotonic();
        let create_content = build_create_event_content(user_id, room_version, config);
        // Resolved here, before `create_content` is moved into the create event write,
        // and reused by every place that must keep creators out of `power_levels.users`
        // (MSC4289 rule 10.4): the default map, `power_level_content_override`, and
        // `initial_state`.
        let creators = creators_of(&create_content, user_id);

        // Every creatable room version derives its id from the create event
        // (MSC4291), so there is no pre-allocation escape hatch any more:
        // `CreateRoomConfig::room_id` was removed under C-5 / decision Q2(a).
        // The invariant is asserted rather than assumed, because a version that
        // carried a server-assigned id would derive the wrong room id below.
        let is_v12_plus = synapse_common::room_versions::room_version_at_least(room_version, 12);
        if !is_v12_plus {
            return Err(ApiError::unsupported_room_version(format!(
                "room version {room_version} cannot be created: only a version whose id is derived from \
                 its create event (room v12+) is creatable"
            )));
        }

        // The create event's id is both the room id (sigil swapped) and the id
        // pinned into its own write, so a non-finalizing writer (the legacy
        // storage path) persists the same identity this derivation used.
        let (room_id, derived_create_event_id) = {
            let placeholder_room_id = self.generate_room_id();
            let parts = synapse_common::pdu::PduParts {
                room_version,
                event_id: None,
                room_id: &placeholder_room_id,
                sender: user_id,
                event_type: "m.room.create",
                content: &create_content,
                state_key: Some(""),
                origin_server_ts: now,
                origin: &self.server_name,
                // `CreationGraph::next` gives the first event of a fresh graph
                // `depth = 1`, and depth takes part in the reference hash.
                depth: 1,
                prev_events: &[],
                auth_events: &[],
                redacts: None,
            };
            let finalized = synapse_federation::event_finalize::finalize_local_pdu(&parts).map_err(|e| {
                ApiError::internal_with_cause("Failed to derive the v12 room id from the create event", e)
            })?;
            let room_id = room_id_from_create_event_id(&finalized.event_id).map_err(|e| {
                ApiError::internal_with_cause(
                    "The create event id is not a v12 reference hash",
                    std::io::Error::other(e.to_string()),
                )
            })?;
            (room_id, finalized.event_id)
        };

        // MSC4284: consult the policy server before beginning the transaction.
        // Placed before tx.begin() so we don't hold a DB transaction open during
        // the policy check HTTP request. No-op when no policy service is configured.
        self.check_create_policy(&room_id, user_id).await?;

        Ok(RoomCreationPrep {
            room_id,
            create_event_id: derived_create_event_id,
            room_version,
            create_content,
            creators,
            join_rule,
            is_public,
            is_trusted_private,
            now,
        })
    }

    /// Stage 3 of [`Self::create_room_inner`]: after the commit, seed the state
    /// record, publish the room summary and alias, invalidate the room-state
    /// cache, and replay the creation events to application services.
    ///
    /// All of it is best-effort: the room already exists, so a failure here is a
    /// warning, never a rollback.
    async fn finalize_room_creation(
        &self,
        room_id: &str,
        user_id: &str,
        config: &CreateRoomConfig,
        join_rule: &str,
    ) -> ApiResult<serde_json::Value> {
        // A1：建房把整段初始状态直接写进事务（`write_creation_event`），绕过了
        // `MessagingService` 那条维护状态记录的缝。A1 之后当前状态读是 fail-closed 的，
        // 所以新房间必须在返回给客户端之前拿到记录，否则在首次「状态写」之前读不出状态
        // （`/state`、`/messages`、`/event`、`/context` 都会失败）。
        //
        // 必须在下方的 appservice 派发**之前** —— 那一步自己就要读房间状态。
        // best-effort：房间已经提交，这里失败不能回滚，只能告警；下一次状态写仍会播种。
        let state_groups = synapse_storage::state_groups::StateGroupStorage::new(self.room_storage.pool());
        let resolution_cache = crate::room::state_record::ResolutionCache::default();
        let record = crate::room::state_record::StateRecord {
            event_reader: self.event_reader.as_ref(),
            room_storage: self.room_storage.as_ref(),
            state_groups: &state_groups,
            resolution_cache: &resolution_cache,
        };
        if let Err(error) = record.seed_new_room(room_id).await {
            ::tracing::warn!(
                error = %error,
                room_id = %room_id,
                "Failed to seed the freshly created room's state record"
            );
        }

        let summary_request = synapse_storage::room_summary::CreateRoomSummaryRequest {
            room_id: room_id.to_string(),
            room_type: config.room_type.clone(),
            name: config.name.clone(),
            topic: config.topic.clone(),
            avatar_url: None,
            canonical_alias: None,
            join_rule: Some(join_rule.to_string()),
            history_visibility: config.history_visibility.clone(),
            guest_access: None,
            is_direct: config.is_direct,
            is_space: Some(config.room_type.as_deref() == Some("m.space")),
        };
        if let Some(ref svc) = self.room_summary_service {
            if let Err(e) = svc.create_summary(summary_request).await {
                ::tracing::warn!(
                    error = %e,
                    room_id = %room_id,
                    room_type = ?config.room_type,
                    join_rule = %join_rule,
                    "Failed to create room summary"
                );
            }
        }

        if let Some(ref alias) = config.room_alias_name {
            let full_alias = format!("#{}:{}", alias, self.server_name);
            validate_room_alias_input(&full_alias)?;
            if let Err(e) = self.room_storage.set_room_alias(room_id, &full_alias, user_id).await {
                ::tracing::warn!(error = %e, room_id = %room_id, room_alias = %full_alias, user_id = %user_id, "Failed to save room alias");
            }
        }

        let room_alias = self.format_room_alias(config.room_alias_name.as_deref());

        // Invalidate room-state cache after room creation writes initial state.
        crate::room_state_cache::invalidate_room_state(&self.cache, room_id).await;

        // After the transaction commits, enqueue the initial state events for
        // any matching application services.  Events created inside the
        // transaction bypass the messaging layer's appservice dispatch, so we
        // replay them here.
        self.dispatch_appservice_events_for_room(room_id).await;

        Ok(Self::build_room_response(room_id, room_alias.as_deref()))
    }

    fn generate_room_id(&self) -> String {
        generate_room_id(&self.server_name)
    }

    /// See [`determine_join_rule`].
    pub(crate) fn determine_join_rule(preset: Option<&str>) -> &'static str {
        match preset {
            Some("public_chat") => "public",
            _ => "invite",
        }
    }

    /// See [`is_public_visibility`].
    pub(crate) fn is_public_visibility(visibility: Option<&str>) -> bool {
        visibility.unwrap_or("private") == "public"
    }

    /// See [`format_room_alias`].
    pub(crate) fn format_room_alias(&self, room_alias_name: Option<&str>) -> Option<String> {
        room_alias_name.map(|a| format!("#{}:{}", a, self.server_name))
    }

    /// See [`build_room_response`].
    pub(crate) fn build_room_response(room_id: &str, room_alias: Option<&str>) -> serde_json::Value {
        json!({
            "room_id": room_id,
            "room_alias": room_alias
        })
    }

    /// After `create_room` commits its transaction, replay the room's
    /// initial state events to any matching application services.
    ///
    /// Events created inside the transaction bypass the messaging layer's
    /// appservice dispatch (which only fires when no transaction is
    /// supplied).  This method queries the committed state events and
    /// enqueues each one so bridges receive the full room creation payload.
    async fn dispatch_appservice_events_for_room(&self, room_id: &str) {
        let Some(app_service_manager) = &self.app_service_manager else {
            return;
        };

        let state_events = match self.event_reader.get_state_events(room_id).await {
            Ok(events) => events,
            Err(error) => {
                ::tracing::warn!(
                    error = %error,
                    room_id = %room_id,
                    "Failed to load state events for appservice dispatch after room creation"
                );
                return;
            }
        };

        for event in state_events {
            if let Err(error) = app_service_manager
                .enqueue_matching_event(
                    &event.event_id,
                    &event.room_id,
                    event.event_type.as_deref().unwrap_or(""),
                    &event.sender,
                    &event.content,
                    event.state_key.as_deref(),
                )
                .await
            {
                ::tracing::warn!(
                    error = %error,
                    event_id = %event.event_id,
                    room_id = %event.room_id,
                    event_type = ?event.event_type,
                    "Failed to enqueue application service event after room creation"
                );
            }
        }
    }
}

/// Everything [`LifecycleService::create_room_inner`] resolves before it opens
/// the transaction: the room identity derived from the create content (MSC4291)
/// plus the defaults every creation event is written with.
pub(super) struct RoomCreationPrep {
    pub(super) room_id: String,
    pub(super) create_event_id: String,
    pub(super) room_version: &'static str,
    pub(super) create_content: serde_json::Value,
    pub(super) creators: BTreeSet<String>,
    pub(super) join_rule: &'static str,
    pub(super) is_public: bool,
    pub(super) is_trusted_private: bool,
    pub(super) now: i64,
}

/// Build the `m.room.create` event content from the room creation config.
///
/// Extracted as a pure function so the content shape (including the
/// `is_direct` flag required by MSC vectors for DM rooms) can be unit-tested
/// without a database. Per the Matrix spec, `is_direct` is only emitted when
/// it is `Some(true)` — clients treat its absence as `false`.
fn build_create_event_content(user_id: &str, room_version: &str, config: &CreateRoomConfig) -> serde_json::Value {
    let mut create_content = json!({
        "creator": user_id,
        "room_version": room_version,
    });
    if let Some(extra) = config.creation_content.as_ref().and_then(|v| v.as_object()) {
        if let Some(map) = create_content.as_object_mut() {
            for (k, v) in extra {
                // `room_version` and `creator` are reserved and set above.
                if matches!(k.as_str(), "room_version" | "creator") {
                    continue;
                }
                map.insert(k.clone(), v.clone());
            }
        }
    }
    if let Some(ref room_type) = config.room_type {
        create_content["type"] = json!(room_type);
    }
    // P0-1: `is_direct` must be present in `m.room.create` so other clients
    // (and the SDK) can identify the room as a direct message. Previously
    // this flag was only persisted to the room summary, which left the create
    // event non-compliant and broke DM detection on the client side.
    if config.is_direct == Some(true) {
        create_content["is_direct"] = json!(true);
    }
    create_content
}

/// The room's creator set, read from the create event content (MSC4289).
///
/// Wrapper rather than a re-implementation: "who is a creator" has exactly one
/// definition in this workspace (`synapse_common::room_creator`), shared with the
/// federation auth rules and [`crate::auth::AuthService`]. A second copy here would
/// drift the moment v12 adds another way to name a creator.
fn creators_of(create_content: &serde_json::Value, sender: &str) -> BTreeSet<String> {
    synapse_common::room_creator::creators_from_create_event(sender, create_content)
}

#[cfg(test)]
mod tests;
