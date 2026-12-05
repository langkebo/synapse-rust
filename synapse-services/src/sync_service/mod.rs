mod api;
mod api_trait;
mod data_fetch;
mod device_lists;
mod event_fetch;
mod filter;
mod history_visibility;
mod lazy_load;
mod metrics;
/// The `push_rules` module.
pub mod push_rules;
mod response;
mod sticky_inject;
#[cfg(test)]
mod tests;
mod types;
pub use api_trait::SyncServiceApi;
pub use types::{
    BuildRoomSyncRequest, BuildRoomSyncValueRequest, BuildSyncResponseRequest, FetchEventsRequest, IncrementalUpdate,
    LazyLoadMembersRequest, LazyLoadedMembersCacheKey, RoomFilter, RoomSyncCounts, RoomSyncState,
    StateEventsBatchParams, SyncEventFormat, SyncFilter, SyncPerformanceSnapshot, SyncRequest, SyncResponseFilter,
    SyncRoomSection, SyncServiceDeps, SyncServiceRequest, SyncState, SyncToken,
};

use crate::*;
use lazy_load::LazyLoadedMemberState;
use lru::LruCache;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Instant;

use synapse_common::*;
use synapse_e2ee::device_keys::DeviceKeyStoreApi;
use synapse_e2ee::key_rotation::KeyRotationStorage;
use synapse_storage::UserRoomMembership;
use tokio::sync::RwLock;

/// The `SyncService` struct.
pub struct SyncService {
    pub(crate) presence_storage: Arc<dyn synapse_storage::presence::PresenceStoreApi>,
    pub(crate) member_storage: Arc<dyn synapse_storage::membership::MemberStoreApi>,
    pub(crate) event_reader: Arc<dyn synapse_storage::event::EventReader>,
    pub(crate) room_account_data_storage: Arc<dyn synapse_storage::room_account_data::RoomAccountDataStoreApi>,
    pub(crate) account_data_storage: Arc<dyn synapse_storage::account_data::AccountDataStoreApi>,
    pub(crate) filter_storage: Arc<dyn synapse_storage::filter::FilterStoreApi>,
    pub(crate) device_storage: Arc<dyn synapse_storage::device::DeviceListStoreApi>,
    pub(crate) device_key_storage: Arc<dyn DeviceKeyStoreApi>,
    pub(crate) key_rotation_storage: KeyRotationStorage,
    pub(crate) to_device_storage: synapse_e2ee::to_device::ToDeviceStorage,
    pub(crate) lazy_loaded_members_cache: Arc<RwLock<LruCache<LazyLoadedMembersCacheKey, LazyLoadedMemberState>>>,
    pub(crate) metrics: Arc<MetricsCollector>,
    pub(crate) performance: synapse_common::config::PerformanceConfig,
    pub(crate) cache: Arc<synapse_cache::CacheManager>,
    /// S6: event-driven wake-up for v2 /sync long-polling.
    pub(crate) event_notifier: Option<crate::event_notifier::EventNotifier>,
    /// MSC4354: sticky events injection for v2 /sync.
    pub(crate) sticky_event_storage: Option<Arc<synapse_storage::sticky_event::StickyEventStorage>>,
    /// Authority for the synced `m.push_rules` account-data event (the `push_rules`
    /// table). `None` in tests ⇒ the spec defaults are emitted.
    pub(crate) push_storage: Option<Arc<dyn synapse_storage::push::PushStoreApi>>,
    /// MSC4210: hide the three legacy mention rules from the `m.push_rules` event.
    pub(crate) msc4210_enabled: bool,
    /// MSC4075: serve the two MatrixRTC rules in the `m.push_rules` event.
    pub(crate) msc4075_enabled: bool,
}

/// Maximum number of (user, device, room) entries kept in the in-memory
/// lazy-loaded members cache **keys** before LRU eviction kicks in. A key is one
/// `(user, device, room)`; its value holds that room's already-sent memberships
/// (member id → event id + response position), i.e. the members the timeline has
/// referenced so far. When the cache is full the least-recently-used key is
/// evicted; this preserves hot keys instead of clearing everything (which could
/// cause a thundering-herd stampede against the database on heavily-shared
/// rooms). The cache is an optimization to avoid repeated DB lookups; an
/// eviction only causes a temporary increase in database queries.
const LAZY_LOADED_MEMBERS_CACHE_MAX_ENTRIES: usize = 50_000;

impl SyncService {
    const TIMESTAMP_TOKEN_MIN: i64 = 1_000_000_000_000;

    /// See [`from_deps`].
    pub fn from_deps(deps: SyncServiceDeps) -> Self {
        Self {
            presence_storage: deps.presence_storage,
            member_storage: deps.member_storage,
            event_reader: deps.event_reader,
            room_account_data_storage: deps.room_account_data_storage,
            account_data_storage: deps.account_data_storage,
            filter_storage: deps.filter_storage,
            device_storage: deps.device_storage,
            device_key_storage: deps.device_key_storage,
            key_rotation_storage: deps.key_rotation_storage,
            to_device_storage: deps.to_device_storage,
            lazy_loaded_members_cache: Arc::new(RwLock::new(LruCache::new(
                // `NonZeroUsize::new` returns `None` only for zero. Our const is
                // 50_000 — always non-zero. We use `new()` + `unwrap_or(NON_ZERO_MIN)`
                // so clippy sees a safe fallback; in practice the fallback never fires.
                NonZeroUsize::new(LAZY_LOADED_MEMBERS_CACHE_MAX_ENTRIES).unwrap_or(NonZeroUsize::MIN),
            ))),
            metrics: deps.metrics,
            performance: deps.performance,
            cache: deps.cache,
            event_notifier: deps.event_notifier,
            sticky_event_storage: deps.sticky_event_storage,
            push_storage: deps.push_storage,
            msc4210_enabled: deps.msc4210_enabled,
            msc4075_enabled: deps.msc4075_enabled,
        }
    }

    /// See [`new`].
    // reason: `new` 是依赖注入构造器：参数就是该类型的全部依赖，改 builder 只是把同一份列表挪到另一处
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        presence_storage: Arc<synapse_storage::presence::PresenceStorage>,
        member_storage: Arc<synapse_storage::membership::RoomMemberStorage>,
        event_storage: Arc<synapse_storage::event::EventStorage>,
        room_account_data_storage: Arc<dyn synapse_storage::room_account_data::RoomAccountDataStoreApi>,
        account_data_storage: Arc<dyn synapse_storage::account_data::AccountDataStoreApi>,
        filter_storage: Arc<dyn synapse_storage::filter::FilterStoreApi>,
        device_storage: Arc<synapse_storage::device::DeviceStorage>,
        device_key_storage: Arc<dyn DeviceKeyStoreApi>,
        key_rotation_storage: KeyRotationStorage,
        to_device_storage: synapse_e2ee::to_device::ToDeviceStorage,
        metrics: Arc<MetricsCollector>,
        performance: synapse_common::config::PerformanceConfig,
        cache: Arc<synapse_cache::CacheManager>,
        event_notifier: Option<crate::event_notifier::EventNotifier>,
    ) -> Self {
        Self::from_deps(SyncServiceDeps {
            presence_storage,
            member_storage,
            event_reader: event_storage,
            room_account_data_storage,
            account_data_storage,
            filter_storage,
            device_storage,
            device_key_storage,
            key_rotation_storage,
            to_device_storage,
            metrics,
            performance,
            cache,
            event_notifier,
            // The concrete `new()` constructor is only used by integration
            // tests that do not exercise MSC4354 sticky events; production
            // wiring builds via `from_deps` with a real sticky storage.
            sticky_event_storage: None,
            // Likewise, `new()` keeps the spec-default push rules; production
            // wiring passes the real `push_rules` table via `from_deps`.
            push_storage: None,
            // `new()` is test-only, so it mirrors the shipped default
            // (`experimental.msc4210_enabled = true`): the integration snapshots
            // must see the same rule set a production deployment serves.
            msc4210_enabled: true,
            // `new()` is test-only, so it mirrors the shipped default
            // (`experimental.msc4075_enabled = false`, same as upstream).
            msc4075_enabled: false,
        })
    }

    /// See [`sync`].
    // reason: `sync` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    pub async fn sync(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        timeout: u64,
        full_state: bool,
        set_presence: &str,
        filter_id: Option<&str>,
        since: Option<&str>,
        use_state_after: bool,
        state_after_is_unstable: bool,
    ) -> ApiResult<serde_json::Value> {
        self.sync_with_request(SyncServiceRequest {
            user_id,
            device_id,
            timeout,
            is_full_state: full_state,
            set_presence,
            filter_id,
            since,
            use_state_after,
            state_after_is_unstable,
        })
        .await
    }

    /// See [`sync_with_request`].
    pub async fn sync_with_request(&self, request: SyncServiceRequest<'_>) -> ApiResult<serde_json::Value> {
        let SyncServiceRequest {
            user_id,
            device_id,
            timeout,
            is_full_state,
            set_presence,
            filter_id,
            since,
            use_state_after,
            state_after_is_unstable,
        } = request;
        let total_started = Instant::now();
        self.update_presence(user_id, set_presence).await?;

        let since_token = since.and_then(SyncToken::parse);

        if let (Some(device_id), Some(token)) = (device_id, &since_token) {
            if let Some(to_device_since) = token.to_device_stream_id {
                let _ = self.to_device_storage.delete_messages_up_to(user_id, device_id, to_device_since).await;
            }
        }

        let response_filter = self.resolve_sync_response_filter(user_id, filter_id).await?;
        let room_filter = response_filter.as_ref().and_then(|filter| filter.room.as_ref());
        let timeline_limit = Self::timeline_limit_from_room_filter(room_filter, self.sync_event_limit());

        let is_incremental = since_token.is_some() && !is_full_state;

        let rooms_started = Instant::now();
        let include_leave = room_filter.and_then(|filter| filter.include_leave).unwrap_or(false);
        let room_memberships = self.member_storage.get_sync_rooms(user_id, include_leave).await?;
        let filtered_memberships = Self::filter_sync_rooms(room_memberships, room_filter);
        let room_sections = Self::room_sections_from_memberships(&filtered_memberships);
        let room_ids = Self::ordered_room_ids(&filtered_memberships);
        let rooms_lookup_ms = rooms_started.elapsed().as_secs_f64() * 1000.0;
        self.observe_histogram("sync_rooms_lookup_duration_ms", rooms_lookup_ms);

        let event_fetch_started = Instant::now();
        let room_events = self
            .fetch_events(FetchEventsRequest {
                user_id,
                device_id,
                room_ids: &room_ids,
                since_token: since_token.as_ref(),
                timeout,
                limit: timeline_limit,
                timeline_filter: room_filter.and_then(|filter| filter.timeline.as_ref()),
                is_incremental,
            })
            .await?;
        let event_fetch_ms = event_fetch_started.elapsed().as_secs_f64() * 1000.0;
        self.observe_histogram("sync_event_fetch_duration_ms", event_fetch_ms);

        let room_count = room_ids.len();
        let event_count = Self::count_events_by_room(&room_events);

        let response_build_started = Instant::now();
        let response = self
            .build_sync_response(BuildSyncResponseRequest {
                user_id,
                device_id,
                room_ids: &room_ids,
                room_sections: &room_sections,
                room_events,
                response_filter: response_filter.as_ref(),
                timeline_limit,
                since_token: &since_token,
                is_incremental,
                use_state_after,
                state_after_is_unstable,
            })
            .await?;
        let response_build_ms = response_build_started.elapsed().as_secs_f64() * 1000.0;
        self.observe_histogram("sync_response_build_duration_ms", response_build_ms);

        let total_ms = total_started.elapsed().as_secs_f64() * 1000.0;
        self.record_sync_request_metrics("sync", total_ms, room_count, event_count, is_incremental);
        self.log_slow_sync_request(&SyncPerformanceSnapshot {
            request_kind: "sync",
            user_id,
            total_ms,
            room_count,
            event_count,
            is_incremental,
            phases: [
                ("rooms_lookup_ms", rooms_lookup_ms),
                ("event_fetch_ms", event_fetch_ms),
                ("response_build_ms", response_build_ms),
            ],
        });

        Ok(response)
    }

    /// See [`room_sync`].
    pub async fn room_sync(
        &self,
        user_id: &str,
        room_id: &str,
        timeout: u64,
        is_full_state: bool,
        since: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        let total_started = Instant::now();
        let since_token = since.and_then(SyncToken::parse);
        let is_incremental = since_token.is_some() && !is_full_state;

        let room_ids = vec![room_id.to_string()];
        let event_fetch_started = Instant::now();
        let room_events = self
            .fetch_events(FetchEventsRequest {
                user_id,
                device_id: None,
                room_ids: &room_ids,
                since_token: since_token.as_ref(),
                timeout,
                limit: self.sync_event_limit(),
                timeline_filter: None,
                is_incremental,
            })
            .await?;
        let event_fetch_ms = event_fetch_started.elapsed().as_secs_f64() * 1000.0;
        self.observe_histogram("room_sync_event_fetch_duration_ms", event_fetch_ms);

        let events = room_events.get(room_id).cloned().unwrap_or_default();
        let event_count = events.len();
        // `m.room.history_visibility` is resolved here so the timeline cut and the
        // unread counts' floor come from one lookup (see `BuildRoomSyncRequest`).
        // A per-room sync is a read path like any other, and this one used to hand
        // a new member the room's pre-join history.
        let history_cut =
            crate::room::messaging::history_visibility::history_cut_with(&*self.event_reader, room_id, user_id).await?;
        // Computed before the room is built (not after) because the lazy-load
        // state records each sent membership against this very position; the
        // later `next_batch` reuses the same value so the two cannot drift.
        let stream_id = Self::next_event_stream_id(&since_token, &room_events, None);
        let room_build_started = Instant::now();
        let room_sync = self
            .build_room_sync(BuildRoomSyncRequest {
                room_id,
                user_id,
                device_id: None,
                events,
                since_token: since_token.as_ref(),
                is_incremental,
                room_filter: None,
                // MSC4222 gates the whole-account `/sync`; the single-room helper
                // has no such opt-in, so it always emits the classic `state`.
                use_state_after: false,
                state_after_is_unstable: false,
                history_cut,
                response_position: stream_id,
            })
            .await?;
        let room_build_ms = room_build_started.elapsed().as_secs_f64() * 1000.0;
        self.observe_histogram("room_sync_build_duration_ms", room_build_ms);

        let mut result = match room_sync {
            serde_json::Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };

        result.insert(
            "next_batch".to_string(),
            json!(SyncToken {
                stream_id,
                room_id: None,
                event_type: None,
                to_device_stream_id: None,
                device_list_stream_id: None,
            }
            .encode()),
        );

        let total_ms = total_started.elapsed().as_secs_f64() * 1000.0;
        self.record_sync_request_metrics("room_sync", total_ms, 1, event_count, is_incremental);
        self.log_slow_sync_request(&SyncPerformanceSnapshot {
            request_kind: "room_sync",
            user_id,
            total_ms,
            room_count: 1,
            event_count,
            is_incremental,
            phases: [("event_fetch_ms", event_fetch_ms), ("room_build_ms", room_build_ms), ("rooms_lookup_ms", 0.0)],
        });

        Ok(serde_json::Value::Object(result))
    }

    /// See [`room_sync_with_timeout`].
    pub async fn room_sync_with_timeout(
        &self,
        user_id: &str,
        room_id: &str,
        timeout: u64,
        is_full_state: bool,
        since: Option<&str>,
    ) -> ApiResult<serde_json::Value> {
        // S13/N6: 外层超时与 /sync 主路径统一为「客户端 timeout + 15s 宽余」。
        // 此前硬编码 60s，客户端 timeout=120s 会在 60s 处被服务端提前截断。
        let server_timeout = synapse_common::constants::sync_server_timeout(timeout);
        let result =
            tokio::time::timeout(server_timeout, self.room_sync(user_id, room_id, timeout, is_full_state, since)).await;

        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => {
                ::tracing::error!(
                    user_id = %user_id,
                    room_id = %room_id,
                    server_timeout_ms = server_timeout.as_millis() as u64,
                    requested_timeout_ms = timeout,
                    is_full_state,
                    since = ?since,
                    error = %error,
                    "Room sync error"
                );
                Err(error)
            }
            Err(_) => {
                ::tracing::error!(
                    user_id = %user_id,
                    room_id = %room_id,
                    server_timeout_ms = server_timeout.as_millis() as u64,
                    requested_timeout_ms = timeout,
                    is_full_state,
                    since = ?since,
                    "Room sync timeout"
                );
                Err(ApiError::internal("Room sync operation timed out".to_string()))
            }
        }
    }

    /// See [`room_unread_counts`].
    ///
    /// The room's `m.room.history_visibility` floor is resolved here so this
    /// single-room view agrees with `/sync` (see
    /// [`HistoryCut::unread_floor_ts`](crate::room::messaging::history_visibility::HistoryCut::unread_floor_ts)).
    pub async fn room_unread_counts(&self, room_id: &str, user_id: &str) -> ApiResult<(i64, i64)> {
        let floor_ts =
            crate::room::messaging::history_visibility::history_cut_with(&*self.event_reader, room_id, user_id)
                .await?
                .unread_floor_ts();
        let (highlight_count, notification_count) = self.get_unread_counts(room_id, user_id, floor_ts).await?;
        Ok((notification_count, highlight_count))
    }

    /// BUS-01：初始同步被房间上限截断时，返回未下发的房间数。
    /// 增量同步按“有变化才出现”过滤，上限不生效，因此恒为 0。
    pub(crate) fn initial_rooms_omitted(requested: usize, included: usize, is_incremental: bool) -> usize {
        if is_incremental {
            0
        } else {
            requested.saturating_sub(included)
        }
    }

    /// See [`rooms_to_include`].
    ///
    /// BUS-01: an initial sync (no `since`) includes every room. `max_rooms`
    /// caps how many rooms get state + timeline materialised in one response
    /// (`0` = unlimited); truncated rooms are logged and surface on a later
    /// incremental sync once they see activity. Incremental syncs are already
    /// bounded by "only changed rooms", so the cap does not apply to them.
    pub(crate) fn rooms_to_include(
        room_ids: &[String],
        room_events: &HashMap<String, Vec<RoomEvent>>,
        changed_members_by_room: &HashMap<String, HashSet<String>>,
        state_change_ts_by_room: &HashMap<String, i64>,
        is_incremental: bool,
        max_rooms: u32,
    ) -> Vec<String> {
        if !is_incremental {
            let limit = max_rooms as usize;
            if limit == 0 || room_ids.len() <= limit {
                return room_ids.to_vec();
            }
            ::tracing::warn!(
                total_rooms = room_ids.len(),
                limit,
                "Initial /sync truncated to the configured room ceiling; \
                 omitted rooms surface on a later incremental sync"
            );
            return room_ids[..limit].to_vec();
        }

        room_ids
            .iter()
            .filter(|room_id| {
                room_events.get(*room_id).is_some_and(|events| !events.is_empty())
                    || changed_members_by_room.get(*room_id).is_some_and(|members| !members.is_empty())
                    || state_change_ts_by_room.get(*room_id).is_some_and(|&ts| ts > 0)
            })
            .cloned()
            .collect()
    }

    /// See [`filter_sync_rooms`].
    pub(crate) fn filter_sync_rooms(
        memberships: Vec<UserRoomMembership>,
        room_filter: Option<&RoomFilter>,
    ) -> Vec<UserRoomMembership> {
        let allowed_rooms = room_filter.and_then(|filter| filter.rooms.as_ref());
        let disallowed_rooms = room_filter.and_then(|filter| filter.not_rooms.as_ref());
        let not_memberships = room_filter.and_then(|filter| filter.not_membership.as_ref());

        memberships
            .into_iter()
            .filter(|membership| {
                if let Some(rooms) = allowed_rooms {
                    if !rooms.is_empty() && !rooms.iter().any(|room| room == &membership.room_id) {
                        return false;
                    }
                }

                if let Some(not_rooms) = disallowed_rooms {
                    if not_rooms.iter().any(|room| room == &membership.room_id) {
                        return false;
                    }
                }

                // MSC4502: Filter by not_membership
                if let Some(not_mems) = not_memberships {
                    if not_mems.iter().any(|m| m == &membership.membership) {
                        return false;
                    }
                }

                true
            })
            .collect()
    }

    /// BUS-01：房间列表顺序必须来自存储层（`get_sync_rooms` 的
    /// `ORDER BY updated_ts DESC NULLS LAST, room_id ASC`），不能从 `HashMap`
    /// 的键迭代顺序重建——后者会打乱初始同步截断时的取舍。
    pub(crate) fn ordered_room_ids(memberships: &[UserRoomMembership]) -> Vec<String> {
        memberships.iter().map(|membership| membership.room_id.clone()).collect()
    }

    /// See [`room_sections_from_memberships`].
    pub(crate) fn room_sections_from_memberships(
        memberships: &[UserRoomMembership],
    ) -> HashMap<String, SyncRoomSection> {
        memberships
            .iter()
            .map(|membership| {
                let section = match membership.membership.as_str() {
                    "leave" => SyncRoomSection::Leave,
                    "invite" => SyncRoomSection::Invite,
                    // A knocked room is neither joined nor invited: `/sync` has a
                    // dedicated `knock` section (C-S spec `rooms.knock`). Leaving
                    // it to the catch-all rendered it as a joined room.
                    "knock" => SyncRoomSection::Knock,
                    _ => SyncRoomSection::Join,
                };
                (membership.room_id.clone(), section)
            })
            .collect()
    }

    /// See [`event_since_ts`].
    pub(crate) fn event_since_ts(since_token: &Option<SyncToken>) -> i64 {
        match since_token {
            // S6: timestamp-based tokens (stream_id >= 1e12) are no longer
            // treated as origin_server_ts. Return 0 so callers fall back to
            // StreamOrdering(0) for a full resync instead of the racy
            // OriginServerTs path that has same-millisecond漏读 risk.
            Some(token) if token.to_device_stream_id.is_some() || token.device_list_stream_id.is_some() => {
                token.stream_id.max(0)
            }
            Some(_) => 0,
            None => 0,
        }
    }

    /// See [`next_event_stream_id`].
    pub(crate) fn next_event_stream_id(
        since_token: &Option<SyncToken>,
        room_events: &HashMap<String, Vec<RoomEvent>>,
        state_change_ts_by_room: Option<&HashMap<String, i64>>,
    ) -> i64 {
        let event_max_stream = room_events.values().flat_map(|v| v.iter()).filter_map(|e| e.stream_ordering).max();
        // S6: state-change positions are stream_ordering (get_state_change_timestamps_batch
        // now returns MAX(stream_ordering)), so they participate in token advance. Without
        // this, a state-only change (timeline filtered out) leaves next_batch unchanged and
        // the client re-receives the same state delta on the next sync.
        let state_max_stream = state_change_ts_by_room.and_then(|m| m.values().copied().max());
        let max_stream = match (event_max_stream, state_max_stream) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        if let Some(max_stream) = max_stream {
            match since_token.as_ref() {
                Some(token) => max_stream.max(token.stream_id),
                None => max_stream,
            }
        } else {
            // S6: no events with stream_ordering — preserve the since_token's
            // stream_id (or 0 if no token). Do NOT fall back to origin_server_ts,
            // which would create a timestamp-based token with same-millisecond
            // race conditions.
            match since_token.as_ref() {
                Some(token) => token.stream_id.max(0),
                None => 0,
            }
        }
    }
}
