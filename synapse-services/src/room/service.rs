use super::RoomSummaryService;
use crate::auth::RoomAuth;
use crate::common::error::{ApiError, ApiResult};
use crate::policy_service::PolicyService;
use futures::StreamExt;
use futures::stream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use synapse_cache::CacheManager;
use synapse_common::current_timestamp_millis;
use synapse_common::generate_event_id;
use synapse_common::task_queue::RedisTaskQueue;
use synapse_common::validation::Validator;
use synapse_storage::room_tag::RoomTagStoreApi;
use synapse_storage::{MemberStoreApi, RoomStoreApi, StateEvent, UserStore};

use super::infrastructure::RoomInfrastructure;
use super::lifecycle::service::{LifecycleService, LifecycleServiceConfig};
use super::membership::service::{MembershipService, MembershipServiceConfig};
use super::messaging::service::{MessagingService, MessagingServiceConfig};
use super::state::service::{RoomStateService, RoomStateServiceConfig};
use super::state_record::ResolutionCache;
pub use synapse_storage::room::{
    RoomSearchCursor, RoomSearchOrder, decode_room_search_cursor, encode_room_search_cursor,
};
pub use synapse_storage::room_tag::RoomTag;
pub use synapse_storage::sticky_event::{MAX_STICKY_DURATION_MS, STICKY_TTL_UNSIGNED_FIELD, StickyEvent};

/// The `CreateRoomConfig` struct.
///
/// `Serialize`/`Deserialize` exist for deferred room creation: B-9 stores the
/// configuration of a one-time invite as `jsonb` and replays it when the token
/// is claimed. Every field is `Option` and the struct has `#[serde(default)]`,
/// so partial (or empty) JSON is valid input.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CreateRoomConfig {
    // The pre-allocated-`room_id` escape hatch was removed under C-5 / decision
    // Q2(a): every creatable room version derives its id from its create event
    // (MSC4291), so an id cannot be chosen before the room exists. See
    // [`RoomService::upgrade_room`] for how upgrades order their writes instead.
    /// The `visibility` field.
    pub visibility: Option<String>,
    /// The `room_alias_name` field.
    pub room_alias_name: Option<String>,
    /// The `name` field.
    pub name: Option<String>,
    /// The `topic` field.
    pub topic: Option<String>,
    /// The `invite_list` field.
    pub invite_list: Option<Vec<String>>,
    /// MSC4491: per-invitee reasons keyed by user_id. Populated when createRoom
    /// `invite` entries are objects with a `reason` field. Included in the
    /// `m.room.member` invite event content.
    pub invite_reasons: Option<std::collections::HashMap<String, String>>,
    /// The `preset` field.
    pub preset: Option<String>,
    /// The `encryption` field.
    pub encryption: Option<String>,
    /// Megolm session 的时间轮换周期（毫秒），写进 `m.room.encryption.rotation_period_ms`。
    ///
    /// B-6：Megolm 没有 break-in recovery，缩短 session 生命周期是唯一可用的缓解手段；
    /// `None` 表示交给客户端默认值（7 天），私密房间不应走这条路。
    pub encryption_rotation_period_ms: Option<i64>,
    /// Megolm session 的消息条数轮换阈值，写进 `m.room.encryption.rotation_period_msgs`。
    pub encryption_rotation_period_msgs: Option<i64>,
    /// The `history_visibility` field.
    pub history_visibility: Option<String>,
    /// The `is_direct` field.
    pub is_direct: Option<bool>,
    /// The `room_type` field.
    pub room_type: Option<String>,
    /// Per Matrix C-S spec, additional state events the client wants applied
    /// after the standard set (m.room.create, m.room.member, power_levels,
    /// join_rules, history_visibility, guest_access, name, topic). Element
    /// uses this to install `m.room.encryption` for DMs.
    pub initial_state: Option<Vec<serde_json::Value>>,
    /// Extra top-level fields for the m.room.create event (e.g. `type`,
    /// `predecessor`). Merged into the create content.
    pub creation_content: Option<serde_json::Value>,
    /// Room version to record on m.room.create. Defaults to the server's
    /// `synapse_common::room_versions::DEFAULT_ROOM_VERSION` when None.
    pub room_version: Option<String>,
    /// Power level overrides applied on top of the spec defaults.
    pub power_level_content_override: Option<serde_json::Value>,
}

/// The `RoomServiceConfig` struct.
pub struct RoomServiceConfig {
    /// The `room_storage` field.
    pub room_storage: Arc<dyn RoomStoreApi>,
    /// The `member_storage` field.
    pub member_storage: Arc<dyn MemberStoreApi>,
    /// The `event_reader` field.
    pub event_reader: Option<Arc<dyn synapse_storage::event::EventReader>>,
    /// The `event_writer` field.
    pub event_writer: Option<Arc<dyn synapse_storage::event::EventWriter>>,
    /// The `room_tag_storage` field.
    pub room_tag_storage: Arc<dyn RoomTagStoreApi>,
    /// The `user_storage` field.
    pub user_storage: Arc<dyn UserStore>,
    /// The `room_auth` field.
    pub room_auth: Arc<dyn RoomAuth>,
    /// The `room_summary_service` field.
    pub room_summary_service: Arc<RoomSummaryService>,
    /// The `validator` field.
    pub validator: Arc<Validator>,
    /// The `server_name` field.
    pub server_name: String,
    /// Worker topology of this instance, consulted once in [`RoomService::new`] to derive
    /// [`RoomService::is_events_writer`]. Tests pass `WorkerConfig::default()` (no workers).
    pub worker: synapse_common::config::worker::WorkerConfig,
    /// The `task_queue` field.
    pub task_queue: Option<Arc<RedisTaskQueue>>,
    /// The `relations_storage` field.
    pub relations_storage: Arc<dyn synapse_storage::relations::RelationsStoreApi>,
    /// The `event_broadcaster` field.
    pub event_broadcaster: Option<Arc<synapse_federation::event_broadcaster::EventBroadcaster>>,
    /// The `app_service_manager` field.
    pub app_service_manager: Option<Arc<crate::application_service::ApplicationServiceManager>>,
    /// Server signing key manager, used to sign locally-produced PDUs before
    /// federating them.  `None` in test setups that don't exercise federation.
    pub key_rotation_manager: Option<Arc<synapse_federation::KeyRotationManager>>,
    /// Outbound federation client, used for make_join/send_join/make_leave/
    /// send_leave/invite flows.  `None` in test setups.
    pub federation_client: Option<Arc<dyn synapse_federation::client_api::FederationClientApi>>,
    #[cfg(feature = "beacons")]
    /// The `beacon_service` field.
    pub beacon_service: Option<Arc<crate::beacon_service::BeaconService>>,
    #[cfg(not(feature = "beacons"))]
    /// The `beacon_service` field.
    pub beacon_service: Option<()>,
    /// The `sticky_event_storage` field.
    pub sticky_event_storage: Arc<synapse_storage::sticky_event::StickyEventStorage>,
    /// The `cache` field.
    pub cache: Arc<CacheManager>,
    /// Optional key-rotation storage injected into the membership sub-service so
    /// that leaving a LOCAL encrypted room marks the megolm session for
    /// rotation (forward secrecy). `None` in test setups.
    pub key_rotation_storage: Option<Arc<dyn synapse_e2ee::key_rotation::KeyRotationStorageApi>>,
    /// Optional DB pool for wrapping multi-event persistence (federation join)
    /// in a single transaction instead of N+1 implicit transactions.
    pub db_pool: Option<sqlx::PgPool>,
    /// P2-3: device-list change recorder threaded into the membership
    /// sub-service so a member transitioning to `join` bumps their entry in
    /// `device_lists_stream` (otherwise clients that already advanced past the
    /// user's key upload never re-fetch their devices). `None` in pool-less
    /// unit setups, matching [`Self::db_pool`].
    pub device_list_storage: Option<Arc<dyn synapse_storage::device::DeviceListStoreApi>>,
    /// MSC4284 — Policy server service for room/user/content moderation.
    /// `None` in test setups or when the policy server is not configured.
    pub policy_service: Option<Arc<PolicyService>>,
    /// The invite policy gate (room lists + invitee account policy).
    /// Required — see [`MembershipService`].
    pub invite_policy_gate: Arc<dyn crate::invite_blocklist_service::InvitePolicyGate>,
    /// The third-party event admission gate, threaded to [`MessagingService`].
    /// Required — see [`crate::module_service::EventAdmissionGate`].
    pub event_admission_gate: Arc<dyn crate::module_service::EventAdmissionGate>,
}

/// The `RoomService` struct.
pub struct RoomService {
    /// Domain sub-service: membership operations (join, leave, invite, etc.)
    pub membership: MembershipService,
    /// Domain sub-service: messaging operations (events, messages, receipts, etc.)
    pub messaging: MessagingService,
    /// Domain sub-service: room state operations (aliases, tags, info, directory, etc.)
    pub state: RoomStateService,
    /// Domain sub-service: room lifecycle operations (create, upgrade, migration)
    pub lifecycle: LifecycleService,
    pub(crate) room_storage: Arc<dyn RoomStoreApi>,
    pub(crate) member_storage: Arc<dyn MemberStoreApi>,
    /// The `user_storage` field.
    pub user_storage: Arc<dyn UserStore>,
    /// The `validator` field.
    pub validator: Arc<Validator>,
    /// The `server_name` field.
    pub server_name: String,
    /// Whether this instance owns the `events` write stream — see [`RoomServiceConfig::worker`].
    pub(crate) owns_events: bool,
    /// The `task_queue` field.
    pub task_queue: Option<Arc<RedisTaskQueue>>,
    /// The `room_summary_service` field.
    pub room_summary_service: Arc<RoomSummaryService>,
    /// Shared infrastructure injected into sub-services.
    pub(crate) infra: RoomInfrastructure,
    pub(crate) sticky_event_storage: Arc<synapse_storage::sticky_event::StickyEventStorage>,
    pub(crate) event_reader: Arc<dyn synapse_storage::event::EventReader>,
}

impl RoomService {
    /// See [`new`]. Errors when a required event reader/writer is missing.
    pub fn new(config: RoomServiceConfig) -> Result<Self, ApiError> {
        let event_reader = config.event_reader.clone().ok_or_else(|| ApiError::internal("event_reader required"))?;
        let event_writer = config.event_writer.clone().ok_or_else(|| ApiError::internal("event_writer required"))?;

        // Build shared infrastructure FIRST so its handles can be cloned into
        // MembershipService/MessagingService. Values are supplied once here and
        // immutable thereafter.
        let infra = RoomInfrastructure {
            event_broadcaster: config.event_broadcaster.clone(),
            app_service_manager: config.app_service_manager.clone(),
            key_rotation_manager: config.key_rotation_manager.clone(),
            federation_client: config.federation_client.clone(),
        };

        // M-5: one resolution cache, shared by both write seams below, so a fork
        // resolved on one request is a hit on the next (see `ResolutionCache`).
        let resolution_cache = ResolutionCache::new();

        let membership_cfg = MembershipServiceConfig {
            member_storage: config.member_storage.clone(),
            room_storage: config.room_storage.clone(),
            event_reader: event_reader.clone(),
            event_writer: event_writer.clone(),
            user_storage: config.user_storage.clone(),
            room_auth: config.room_auth.clone(),
            server_name: config.server_name.clone(),
            federation_client: infra.federation_client.clone(),
            key_rotation_manager: infra.key_rotation_manager.clone(),
            event_broadcaster: infra.event_broadcaster.clone(),
            room_summary_service: config.room_summary_service.clone(),
            cache: config.cache.clone(),
            resolution_cache: resolution_cache.clone(),
            key_rotation_storage: config.key_rotation_storage.clone(),
            app_service_manager: config.app_service_manager.clone(),
            db_pool: config.db_pool.clone(),
            device_list_storage: config.device_list_storage.clone(),
            policy_service: config.policy_service.clone(),
            invite_policy_gate: config.invite_policy_gate.clone(),
            event_admission_gate: config.event_admission_gate.clone(),
        };
        let membership = MembershipService::new(membership_cfg);

        let messaging_cfg = MessagingServiceConfig {
            event_reader: event_reader.clone(),
            event_writer: event_writer.clone(),
            room_storage: config.room_storage.clone(),
            member_storage: config.member_storage.clone(),
            server_name: config.server_name.clone(),
            #[cfg(feature = "beacons")]
            beacon_service: config.beacon_service.clone(),
            #[cfg(not(feature = "beacons"))]
            beacon_service: None,
            relations_storage: config.relations_storage.clone(),
            event_broadcaster: infra.event_broadcaster.clone(),
            app_service_manager: infra.app_service_manager.clone(),
            key_rotation_manager: infra.key_rotation_manager.clone(),
            room_summary_service: config.room_summary_service.clone(),
            cache: config.cache.clone(),
            resolution_cache,
            event_admission_gate: config.event_admission_gate.clone(),
        };
        let messaging = MessagingService::new(messaging_cfg);

        let state_cfg = RoomStateServiceConfig {
            room_storage: config.room_storage.clone(),
            member_storage: config.member_storage.clone(),
            event_reader: event_reader.clone(),
            event_writer: event_writer.clone(),
            room_tag_storage: config.room_tag_storage.clone(),
            user_storage: config.user_storage.clone(),
            server_name: config.server_name.clone(),
        };
        let state = RoomStateService::new(state_cfg);

        let lifecycle_cfg = LifecycleServiceConfig {
            room_storage: config.room_storage.clone(),
            member_storage: config.member_storage.clone(),
            event_reader: event_reader.clone(),
            event_writer: event_writer.clone(),
            user_storage: config.user_storage.clone(),
            validator: config.validator.clone(),
            server_name: config.server_name.clone(),
            room_summary_service: Some(config.room_summary_service.clone()),
            cache: config.cache.clone(),
            app_service_manager: config.app_service_manager.clone(),
            // MSC4284: room creation policy enforcement lives in the
            // lifecycle sub-service; join/invite live in membership.
            policy_service: config.policy_service.clone(),
            event_admission_gate: config.event_admission_gate.clone(),
        };
        let lifecycle = LifecycleService::new(lifecycle_cfg);

        Ok(Self {
            membership,
            messaging,
            state,
            lifecycle,
            room_storage: config.room_storage,
            member_storage: config.member_storage,
            user_storage: config.user_storage,
            room_summary_service: config.room_summary_service,
            validator: config.validator,
            server_name: config.server_name,
            owns_events: crate::worker::write_streams::owns_events_dispatch(&config.worker),
            task_queue: config.task_queue,
            infra,
            sticky_event_storage: config.sticky_event_storage,
            event_reader: event_reader.clone(),
        })
    }

    /// See [`room_summary_service`].
    pub fn room_summary_service(&self) -> &RoomSummaryService {
        &self.room_summary_service
    }

    /// See [`membership`].
    pub fn membership(&self) -> &MembershipService {
        &self.membership
    }

    /// See [`messaging`].
    pub fn messaging(&self) -> &MessagingService {
        &self.messaging
    }

    /// See [`state`].
    pub fn state(&self) -> &RoomStateService {
        &self.state
    }

    /// See [`lifecycle`].
    pub fn lifecycle(&self) -> &LifecycleService {
        &self.lifecycle
    }

    /// See [`dispatch_appservice_event`].
    pub async fn dispatch_appservice_event(
        &self,
        event_id: &str,
        room_id: &str,
        event_type: &str,
        sender: &str,
        content: &serde_json::Value,
        state_key: Option<&str>,
    ) {
        let Some(app_service_manager) = &self.infra.app_service_manager else {
            return;
        };

        if let Err(error) =
            app_service_manager.enqueue_matching_event(event_id, room_id, event_type, sender, content, state_key).await
        {
            ::tracing::warn!(
                error = %error,
                event_id = %event_id,
                room_id = %room_id,
                event_type = %event_type,
                "Failed to enqueue application service event"
            );
        }
    }

    /// See [`get_room`].
    pub async fn get_room(&self, room_id: &str) -> ApiResult<serde_json::Value> {
        let room = self
            .room_storage
            .get_room(room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room", e))?;

        match room {
            Some(r) => Ok(json!({
                "room_id": r.room_id,
                "name": r.name,
                "topic": r.topic,
                "canonical_alias": r.canonical_alias,
                "is_public": r.is_public,
                "creator": r.creator_user_id,
                "join_rule": r.join_rule
            })),
            None => Err(ApiError::not_found("Room not found".to_string())),
        }
    }

    /// Collect child room summaries for space hierarchy.
    ///
    /// Given a list of child room IDs, loads room metadata and state events
    /// in batches and returns JSON summaries suitable for inclusion in a
    /// room hierarchy response.
    pub async fn collect_child_rooms(&self, child_room_ids: &[String]) -> ApiResult<Vec<Value>> {
        if child_room_ids.is_empty() {
            return Ok(Vec::new());
        }

        let rooms_batch = self
            .room_storage
            .get_rooms_batch(child_room_ids)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to load child rooms", e))?;
        let mut map = HashMap::new();
        for room in rooms_batch {
            map.insert(room.room_id.clone(), room);
        }

        let state_batch = self
            .event_reader
            .get_state_events_batch(child_room_ids)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to load child state events", e))?;

        let mut child_rooms = Vec::new();
        for rid in child_room_ids {
            if let Some(child_room) = map.get(rid) {
                let child_state_events: &[StateEvent] = state_batch.get(rid).map_or(&[], |v| v.as_slice());
                let child_room_type = child_state_events
                    .iter()
                    .find(|e| e.event_type.as_deref() == Some("m.room.create"))
                    .and_then(|e| e.content.get("type"))
                    .and_then(|v: &Value| v.as_str())
                    .map_or(Value::Null, |s: &str| Value::String(s.to_string()));
                child_rooms.push(json!({
                    "room_id": child_room.room_id,
                    "name": child_room.name,
                    "topic": child_room.topic,
                    "avatar_url": child_room.avatar_url,
                    "join_rule": child_room.join_rule,
                    "guest_access": if child_room.is_public { "can_join" } else { "forbidden" },
                    "guest_can_join": child_room.is_public,
                    "world_readable": child_room.history_visibility == "world_readable",
                    "num_joined_members": child_room.member_count,
                    "children": [],
                    "children_state": [],
                    "room_type": child_room_type,
                    "required_state_info": []
                }));
            }
        }
        Ok(child_rooms)
    }

    /// See [`upgrade_room`].
    ///
    /// `additional_creators` carries MSC4289's extra creators for the
    /// replacement room. The field only exists in room versions that define the
    /// rule (v12+), so it is dropped for older targets rather than written into
    /// a create event that cannot interpret it.
    pub async fn upgrade_room(
        &self,
        old_room_id: &str,
        new_version: &str,
        user_id: &str,
        additional_creators: &[String],
    ) -> ApiResult<String> {
        let old_room = self
            .room_storage
            .get_room(old_room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get old room", e))?
            .ok_or_else(|| ApiError::not_found("Room not found".to_string()))?;

        // Fetch old room members BEFORE creating the tombstone, so we can
        // invite them to the replacement room.  We collect joined members
        // excluding the upgrading user (who is auto-invited via create_room).
        let old_members = self
            .member_storage
            .get_room_members(old_room_id, "join")
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to fetch old room members for migration", e))?;
        let members_to_invite: Vec<String> =
            old_members.into_iter().map(|m| m.user_id).filter(|uid| uid != user_id).collect();

        // MSC4291: the replacement room's id *is* its create event's id, so the
        // room must be created before the tombstone that names it. (The reverse
        // order used to exist for v1-v11, where the replacement's
        // `predecessor.event_id` had to name the tombstone; that whole path went
        // with the pre-allocated id under C-5, because v1-v11 are no longer
        // creatable — G-1.)
        //
        // `predecessor.event_id` is deprecated by MSC4291 for exactly this reason
        // (the tombstone cannot be named before it exists) and is omitted;
        // `predecessor.room_id` stays, because the old room does exist.
        // P1-1: `D-100` deleted the old `copy_room_state` helper and nothing
        // replaced it, so a v12 upgrade silently dropped the old room's state —
        // a public room came back invite-only, and power levels / aliases /
        // ACLs / avatar / guest access / room type were all lost.
        //
        // Upstream `RoomUpgradeHandler._upgrade_room` copies exactly these types
        // through `initial_state`; the create transaction then writes them as
        // real state events (`create.rs` uses the copied `m.room.join_rules` to
        // update `rooms.join_rule` too, so sync and the directory stay honest).
        //
        // `name` / `topic` still travel through their dedicated `CreateRoomConfig`
        // fields. `history_visibility` / `encryption` are copied from state as
        // well because the `rooms` columns can be stale; `create.rs` skips its
        // own encryption write when `initial_state` already carries one.
        let old_state = self
            .event_reader
            .get_state_events(old_room_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to read old room state for migration", e))?;
        let mut migrated_state = Vec::new();
        let mut old_room_type: Option<String> = None;
        for event in &old_state {
            let Some(event_type) = event.event_type.as_deref() else { continue };
            if event_type == "m.room.create" {
                // Spaces (`m.space`) must stay spaces after an upgrade.
                old_room_type = event.content.get("type").and_then(|v| v.as_str()).map(str::to_string);
                continue;
            }
            if !super::UPGRADE_MIGRATED_STATE_TYPES.contains(&event_type) {
                continue;
            }
            migrated_state.push(json!({
                "type": event_type,
                "state_key": event.state_key.clone().unwrap_or_default(),
                "content": event.content.clone(),
            }));
        }

        let make_config = |creation_content: serde_json::Value| CreateRoomConfig {
            visibility: Some(if old_room.is_public { "public".to_string() } else { "private".to_string() }),
            room_alias_name: None,
            name: Some(old_room.name.clone().unwrap_or_else(|| "Upgraded Room".to_string())),
            topic: old_room.topic.clone(),
            invite_list: Some(vec![user_id.to_string()]),
            // BUS-10: the preset used to be hardcoded to `private_chat`, so a
            // public room's replacement was created with invite-only defaults
            // (create.rs derives `rooms.is_public` / guest access from it) even
            // though the copied `m.room.join_rules` later corrected join_rule.
            preset: Some(if old_room.is_public { "public_chat" } else { "private_chat" }.to_string()),
            encryption: old_room.encryption.clone(),
            history_visibility: Some(old_room.history_visibility.clone()),
            is_direct: None,
            room_type: old_room_type.clone(),
            room_version: Some(new_version.to_string()),
            creation_content: Some(creation_content),
            initial_state: if migrated_state.is_empty() { None } else { Some(migrated_state.clone()) },
            ..Default::default()
        };

        let tombstone_content = |replacement: &str| {
            json!({
                "body": "This room has been replaced",
                "replacement_room": replacement,
            })
        };

        // Replacement first: its id comes from the create event.
        let mut replacement_content = json!({ "predecessor": { "room_id": old_room_id } });
        if !additional_creators.is_empty()
            && synapse_federation::event_auth::rules::enforces_additional_creators_rule(new_version)
        {
            replacement_content["additional_creators"] = json!(additional_creators);
        }
        let replacement_room = self.lifecycle.create_room(user_id, make_config(replacement_content)).await?;
        let new_room_id = replacement_room
            .get("room_id")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ApiError::internal("Room upgrade did not return replacement room"))?
            .to_string();

        // BUS-10: auto-join the upgrading user *before* tombstoning the old room.
        // The old code logged the failure and still tombstoned, leaving the
        // upgrade half-done (old room closed, creator not in the replacement).
        // Failing here leaves the old room usable and the request retryable.
        self.membership.join_room(&new_room_id, user_id).await.map_err(|e| {
            ApiError::internal_with_cause("Failed to auto-join the upgrading user to the replacement room", e)
        })?;

        // BUS-10: move the old room's local aliases onto the replacement. The
        // copied `m.room.canonical_alias` state alone left the alias table
        // pointing at the tombstoned room, so `#room:server` resolved to a dead
        // room. Best-effort per alias with rollback, so one clash does not abort
        // the whole upgrade.
        self.migrate_room_aliases(old_room_id, &new_room_id, user_id).await;

        let tombstone = self
            .messaging
            .create_event(
                synapse_storage::CreateEventParams {
                    event_id: generate_event_id(&self.server_name),
                    room_id: old_room_id.to_string(),
                    user_id: user_id.to_string(),
                    event_type: "m.room.tombstone".to_string(),
                    content: tombstone_content(&new_room_id),
                    state_key: Some("".to_string()),
                    origin_server_ts: current_timestamp_millis(),
                    redacts: None,
                },
                None,
            )
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create tombstone event", e))?;
        let tombstone_event_id = tombstone.event_id;

        ::tracing::info!(
            old_room_id = %old_room_id,
            new_room_id = %new_room_id,
            tombstone_event_id = %tombstone_event_id,
            "Room upgraded: tombstone event created and broadcast"
        );

        // Phase 1: Partition members into local vs remote.
        // `is_remote_user` is a cheap synchronous check (string parsing).
        let mut locals = Vec::with_capacity(members_to_invite.len());
        let mut remotes = Vec::with_capacity(members_to_invite.len());
        for uid in &members_to_invite {
            if self.membership.is_remote_user(uid) {
                remotes.push(uid.clone());
            } else {
                locals.push(uid.clone());
            }
        }

        // Phase 2: Invite local users concurrently.
        // MembershipService is Arc-based (Clone), so cloning is cheap and safe for
        // use inside concurrent futures — no shared mutable state.
        let membership = self.membership.clone();
        let new_room_id = new_room_id.clone();
        let inviter_id = user_id.to_string();
        let old_room_id_owned = old_room_id.to_string();

        let local_futures: Vec<_> = locals
            .iter()
            .map(|invitee_id| {
                let membership = membership.clone();
                let new_room_id = new_room_id.clone();
                let inviter_id = inviter_id.clone();
                let old_room_id = old_room_id_owned.clone();
                let invitee_id = invitee_id.clone();
                async move {
                    if let Err(e) = membership.invite_user(&new_room_id, &inviter_id, &invitee_id, None).await {
                        ::tracing::warn!(
                            old_room_id = %old_room_id,
                            new_room_id = %new_room_id,
                            invitee_id = %invitee_id,
                            error = %e,
                            "Failed to invite former member to replacement room (local path)"
                        );
                    }
                }
            })
            .collect();
        // Local invites: gather all results. Per-invite failures are warn-only
        // (logged inside the closure) and do not fail the upgrade — matches
        // Synapse behavior where a single invitee failure does not abort the
        // whole room upgrade.
        let _: Vec<()> = futures::future::join_all(local_futures).await;

        // Phase 3: Invite remote users via federation concurrently, with bounded
        // concurrency.  Remote servers may be slow or unreachable; we limit
        // in-flight requests to avoid overwhelming them (matches Synapse's default
        // `join_max_concurrency = 16`).  Failures are logged but do not block
        // the upgrade — the room is functional even if some former members were
        // not re-invited automatically.
        const FEDERATION_INVITE_CONCURRENCY: usize = 16;
        let remote_futures: Vec<_> = remotes
            .iter()
            .map(|invitee_id| {
                let membership = membership.clone();
                let new_room_id = new_room_id.clone();
                let inviter_id = inviter_id.clone();
                let old_room_id = old_room_id_owned.clone();
                let invitee_id = invitee_id.clone();
                async move {
                    if let Err(e) = membership.invite_user(&new_room_id, &inviter_id, &invitee_id, None).await {
                        ::tracing::warn!(
                            old_room_id = %old_room_id,
                            new_room_id = %new_room_id,
                            invitee_id = %invitee_id,
                            error = %e,
                            "Failed to invite former member to replacement room (federation path)"
                        );
                    }
                }
            })
            .collect();
        // Federation invites: always collect all results so a slow remote server
        // cannot block other invites.  Individual failures are warn-only (logged
        // inside the closure above).
        let _: Vec<()> = stream::iter(remote_futures).buffer_unordered(FEDERATION_INVITE_CONCURRENCY).collect().await;

        // D-100：这里原先顺手把旧房间的状态事件搬到新房间（copy_room_state → room_state_events），
        // 但该表全仓没有任何读者 ⇒ 搬迁没有任何可观察效果，已连同表一起删除。
        // 新房间的状态由升级流程自己创建的 create/power_levels/tombstone 等状态事件承载。

        Ok(new_room_id)
    }

    /// BUS-10: move the old room's local aliases onto the replacement room.
    ///
    /// `create_room` copies `m.room.canonical_alias` as *state*, but the
    /// `room_aliases` resolution table is keyed by alias, so without this the old
    /// alias kept resolving to the tombstoned room. Per-alias best-effort with
    /// rollback: a clash with an unrelated room must not abort the upgrade.
    async fn migrate_room_aliases(&self, old_room_id: &str, new_room_id: &str, user_id: &str) {
        let aliases = match self.room_storage.get_room_aliases(old_room_id).await {
            Ok(aliases) => aliases,
            Err(error) => {
                ::tracing::warn!(old_room_id = %old_room_id, %error, "Failed to list the old room's aliases");
                return;
            }
        };

        for alias in aliases {
            if let Err(error) = self.room_storage.remove_room_alias_by_name(&alias).await {
                ::tracing::warn!(%alias, %error, "Failed to release the old room's alias");
                continue;
            }
            if let Err(error) = self.room_storage.set_room_alias(new_room_id, &alias, user_id).await {
                ::tracing::warn!(%alias, %error, new_room_id = %new_room_id, "Failed to bind the alias to the replacement room");
                if let Err(restore_error) = self.room_storage.set_room_alias(old_room_id, &alias, user_id).await {
                    ::tracing::warn!(%alias, %restore_error, "Failed to restore the alias to the old room");
                }
            } else {
                ::tracing::info!(%alias, old_room_id = %old_room_id, new_room_id = %new_room_id, "Moved room alias to replacement room");
            }
        }
    }

    /// See [`set_is_sticky_event`].
    ///
    /// MSC4354: When a sticky event is set/updated, broadcast an EDU to federated peers
    /// so they can maintain consistent sticky event state across the federation.
    ///
    /// `sticky_duration_ms` is the optional MSC4354 duration
    /// (`org.matrix.msc4354.sticky_duration_ms`); `None` keeps the historical
    /// "never expires" behaviour. Out-of-range values are **client errors**, not
    /// 500s: they are rejected before anything is persisted.
    pub async fn set_is_sticky_event(
        &self,
        room_id: &str,
        user_id: &str,
        event_id: &str,
        event_type: &str,
        is_sticky: bool,
        sticky_duration_ms: Option<i64>,
    ) -> ApiResult<()> {
        // Persist the sticky event metadata
        self.sticky_event_storage
            .set_is_sticky_event(room_id, user_id, event_id, event_type, is_sticky, sticky_duration_ms)
            .await
            .map_err(|e| match e {
                synapse_storage::sticky_event::SetStickyEventError::Duration(inner) => {
                    ApiError::invalid_param(inner.to_string())
                }
                other @ synapse_storage::sticky_event::SetStickyEventError::Database(_) => {
                    ApiError::internal_with_cause("Failed to set sticky event", other)
                }
            })?;

        // MSC4354: broadcast to peers. Anti-loop lives in `broadcast_sticky_event_update`
        // (it compares the server segment); this condition holds for local users too.
        if is_sticky && user_id != self.server_name {
            self.broadcast_sticky_event_update(room_id, user_id, event_id, event_type, true, sticky_duration_ms)
                .await?;
        }

        Ok(())
    }

    /// See [`get_is_sticky_event`].
    pub async fn get_is_sticky_event(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
    ) -> ApiResult<Option<synapse_storage::sticky_event::StickyEvent>> {
        self.sticky_event_storage
            .get_is_sticky_event(room_id, user_id, event_type)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get sticky event", e))
    }

    /// See [`get_all_is_sticky_events`].
    pub async fn get_all_is_sticky_events(
        &self,
        room_id: &str,
        user_id: &str,
    ) -> ApiResult<Vec<synapse_storage::sticky_event::StickyEvent>> {
        self.sticky_event_storage
            .get_all_is_sticky_events(room_id, user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get all sticky events", e))
    }

    /// See [`clear_is_sticky_event`].
    ///
    /// MSC4354: When a sticky event is cleared, broadcast an EDU to federated peers
    /// so they can remove the sticky event from their local state.
    pub async fn clear_is_sticky_event(&self, room_id: &str, user_id: &str, event_type: &str) -> ApiResult<()> {
        // Persist the sticky event clearance
        self.sticky_event_storage
            .clear_is_sticky_event(room_id, user_id, event_type)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to clear sticky event", e))?;

        // MSC4354: broadcast the removal. Anti-loop: see `broadcast_sticky_event_update`.
        if user_id != self.server_name {
            self.broadcast_sticky_event_update(room_id, user_id, "", event_type, false, None).await?;
        }

        Ok(())
    }

    /// Broadcast sticky event update EDU to federated peers (MSC4354).
    ///
    /// This implements the eager push semantics required by MSC4354:
    /// - When a sticky event is set (`is_sticky = true`), broadcast the event metadata
    /// - When a sticky event is cleared (`is_sticky = false`), broadcast a removal notification
    ///
    /// The EDU format follows the project's convention of using `stream ordering`
    /// for filtering rather than the official `state_after` mechanism.
    async fn broadcast_sticky_event_update(
        &self,
        room_id: &str,
        user_id: &str,
        event_id: &str,
        event_type: &str,
        is_sticky: bool,
        sticky_duration_ms: Option<i64>,
    ) -> ApiResult<()> {
        // Anti-loop: never re-broadcast a change that originated from a federated peer.
        // 入站 EDU 用远端裸 origin 作 `user_id`（无 `:` ⇒ `next_back()` 取整串），本地
        // 用户是 `@u:server`；这是**唯一**的反环判断，删掉后两个服务器会互相转发。
        let sender_server = synapse_common::types::mxid_server_segment(user_id);
        if sender_server != self.server_name {
            tracing::debug!(
                room_id = %room_id,
                origin = %user_id,
                event_type = %event_type,
                "Skipping federation broadcast for sticky event change originating from federated peer"
            );
            return Ok(());
        }

        let Some(broadcaster) = &self.infra.event_broadcaster else {
            tracing::debug!("EventBroadcaster not configured, skipping sticky event federation broadcast");
            return Ok(());
        };

        // Construct MSC4354 sticky event EDU. 与补发路径共用同一份构造，见
        // `sticky_catch_up::build_sticky_edu`（字段一旦分叉，对端会把同一条置顶
        // 看成两种变更）。
        let sticky_edu = super::sticky_catch_up::build_sticky_edu(
            &self.server_name,
            room_id,
            event_id,
            event_type,
            is_sticky,
            sticky_duration_ms,
        );

        tracing::info!(
            room_id = %room_id,
            event_type = %event_type,
            event_id = %event_id,
            is_sticky = %is_sticky,
            "Broadcasting MSC4354 sticky event EDU to federation"
        );

        let _ = broadcaster.broadcast_edu_to_room(room_id, &sticky_edu, &self.server_name).await.map_err(|e| {
            tracing::warn!(
                room_id = %room_id,
                event_type = %event_type,
                "Failed to broadcast sticky event EDU to federation: {}",
                e
            );
            e
        });

        Ok(())
    }
}

#[cfg(feature = "friends")]
impl From<crate::friend_room_service::FriendRoomCreateRoomConfig> for CreateRoomConfig {
    fn from(config: crate::friend_room_service::FriendRoomCreateRoomConfig) -> Self {
        Self {
            visibility: config.visibility,
            room_alias_name: config.room_alias_name,
            name: config.name,
            topic: config.topic,
            invite_list: config.invite_list,
            invite_reasons: None,
            preset: config.preset,
            encryption: config.encryption,
            encryption_rotation_period_ms: config.encryption_rotation_period_ms,
            encryption_rotation_period_msgs: config.encryption_rotation_period_msgs,
            history_visibility: config.history_visibility,
            is_direct: config.is_direct,
            room_type: config.room_type,
            initial_state: config.initial_state,
            creation_content: config.creation_content,
            room_version: config.room_version,
            power_level_content_override: config.power_level_content_override,
        }
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
