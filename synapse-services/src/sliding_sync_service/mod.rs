use serde::{Deserialize, Serialize};
use std::sync::Arc;
use synapse_cache::CacheManager;
use synapse_common::config::PerformanceConfig;
use synapse_common::metrics::MetricsCollector;
use synapse_e2ee::device_keys::DeviceKeyStoreApi;
use synapse_e2ee::to_device::ToDeviceStorage;
pub use synapse_storage::sliding_sync::{
    decode_room_token_sync_cursor, encode_room_token_sync_cursor, RoomTokenSyncCursor, SlidingSyncRequest,
    SlidingSyncResponse,
};
use synapse_storage::SlidingSyncStoreApi;

mod connections;
mod extensions;
mod extensions_sticky;
mod filters;
mod metadata;
mod state;
mod sync;
mod timeline;

#[cfg(test)]
mod tests;

/// Default TTL for sliding sync connections: 30 minutes in milliseconds.
const CONNECTION_TTL_MS: i64 = 30 * 60 * 1000;

/// Maximum number of tracked connections (LRU capacity cap).
const MAX_TRACKED_CONNECTIONS: u64 = 10_000;

/// MSC4186: TTL for txn_id idempotency cache. Retries within this window
/// receive the cached response. Matches Synapse's default of 5 minutes.
///
/// 内存修复：原 TTL 5 分钟 + 容量 10000 导致 txn_id 缓存稳态 ~1.7GB（每条
/// response 含 lists/rooms 大 serde_json::Value，clone 深拷贝）。jemalloc prof
/// 实测 clone_subtree(SlidingSyncResponse::clone) 占稳态 98.7%。将 TTL 降到 1
/// 分钟、容量降到 1000，把稳态压到 ~170MB，仍在 MSC4186 幂等重试窗口内。
const TXN_ID_CACHE_TTL_MS: u64 = 60 * 1000;

/// MSC4186: Maximum number of cached txn_id responses per service instance.
/// Bounds memory usage under retry storms; LRU eviction applies beyond this.
const MAX_TXN_ID_CACHE_ENTRIES: u64 = 1_000;

/// Histogram name used to track sliding sync response latency (ms).
const SLIDING_SYNC_LATENCY_HISTOGRAM: &str = "sliding_sync_request_duration_ms";

/// Counter name used to track slow sliding sync requests (those exceeding
/// the configured latency threshold).
const SLIDING_SYNC_SLOW_REQUESTS_COUNTER: &str = "sliding_sync_slow_requests_total";

/// 3-R3: reconcile 失败计数（成员/物化房间读取、清理、单房间物化）。
const SLIDING_SYNC_RECONCILE_FAILURES_COUNTER: &str = "sliding_sync_reconcile_failures_total";

/// 3-R3: 过期连接 GC 失败计数。
const SLIDING_SYNC_GC_FAILURES_COUNTER: &str = "sliding_sync_gc_failures_total";

/// Maximum time an idle incremental sliding sync is held open before returning
/// an (empty) response. Caps worst-case latency and prevents a client from
/// forcing the server to wait indefinitely via a huge `timeout`.
const MAX_SLIDING_SYNC_IDLE_WAIT_MS: u64 = 30_000;

/// Default idle wait when the client omits the `timeout` field.
const DEFAULT_SLIDING_SYNC_IDLE_WAIT_MS: u64 = 10_000;

/// The `SlidingSyncService` struct.
#[derive(Clone)]
pub struct SlidingSyncService {
    storage: Arc<dyn SlidingSyncStoreApi>,
    cache: Arc<CacheManager>,
    event_reader: Arc<dyn synapse_storage::event::EventReader>,
    device_key_storage: Arc<dyn DeviceKeyStoreApi>,
    typing_service: Arc<crate::typing_service::TypingService>,
    presence_storage: Arc<dyn synapse_storage::presence::PresenceStoreApi>,
    member_storage: Arc<dyn synapse_storage::membership::MemberStoreApi>,
    device_storage: Arc<dyn synapse_storage::device::DeviceListStoreApi>,
    to_device_storage: ToDeviceStorage,
    /// B-4204: User storage for profile_updates extension.
    /// Used to fetch profile updates for shared room members.
    user_storage: Arc<dyn synapse_storage::user::UserStore>,
    /// MSC4354: Sticky event storage. When present, sticky events for each
    /// room are injected into the sliding sync room response as
    /// `sticky_events`. `None` disables the integration (e.g. in tests
    /// that don't exercise sticky events).
    sticky_event_storage: Option<Arc<synapse_storage::sticky_event::StickyEventStorage>>,
    /// Tracks last-access timestamp per (user_id, device_id, conn_id) for LRU + TTL GC.
    connection_tracker: Arc<moka::sync::Cache<String, i64>>,
    /// K-82/V-06: serializes reconcile per (user_id, device_id, conn_id) so a
    /// concurrent initial sync cannot observe an unfinished reconcile.
    reconcile_locks: Arc<dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// MSC4186: txn_id idempotency cache. When a request carries a `txn_id`,
    /// the server caches the response keyed by `(user_id, device_id, txn_id)`
    /// and returns the cached body for subsequent retries with the same
    /// `txn_id`. Bounded by `MAX_TXN_ID_CACHE_ENTRIES` with a TTL of
    /// `TXN_ID_CACHE_TTL_MS` to prevent unbounded growth and stale entries.
    txn_id_cache: Arc<moka::future::Cache<String, SlidingSyncResponse>>,
    /// Metrics collector used to record sync latency histograms and slow
    /// request counters. Acts as the performance rollback gate for
    /// sliding sync (see Synapse v1.153.0rc3 revert lesson).
    metrics: Arc<MetricsCollector>,
    /// Sliding sync response latency threshold in milliseconds. Responses
    /// slower than this trigger a warning log and increment the slow
    /// request counter.
    latency_threshold_ms: u64,
    /// Wake-up channel used to implement long-polling. When present, an
    /// incremental sync that has nothing to return parks on this notifier
    /// instead of returning immediately, and is woken the moment an event
    /// lands for the user or one of their rooms. `None` disables long-polling
    /// and falls back to a plain timed wait (used by tests and benchmarks).
    event_notifier: Option<crate::event_notifier::EventNotifier>,
}

/// The `RoomSubscriptionConfig` struct.
#[derive(Debug, Clone, Default)]
pub(crate) struct RoomSubscriptionConfig {
    pub(crate) timeline_limit: Option<u32>,
    pub(crate) required_state: Option<Vec<Vec<String>>>,
}

/// The `SlidingListWindowSnapshot` struct.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct SlidingListWindowSnapshot {
    pub(crate) ranges: Vec<SlidingListRangeSnapshot>,
}

/// The `SlidingListRangeSnapshot` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SlidingListRangeSnapshot {
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) room_ids: Vec<String>,
}

impl SlidingSyncService {
    /// See [`new`].
    // reason: `new` 是依赖注入构造器：参数就是该类型的全部依赖，改 builder 只是把同一份列表挪到另一处
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        storage: Arc<dyn SlidingSyncStoreApi>,
        cache: Arc<CacheManager>,
        event_reader: Arc<dyn synapse_storage::event::EventReader>,
        device_key_storage: Arc<dyn DeviceKeyStoreApi>,
        typing_service: Arc<crate::typing_service::TypingService>,
        presence_storage: Arc<dyn synapse_storage::presence::PresenceStoreApi>,
        member_storage: Arc<dyn synapse_storage::membership::MemberStoreApi>,
        device_storage: Arc<dyn synapse_storage::device::DeviceListStoreApi>,
        to_device_storage: ToDeviceStorage,
        user_storage: Arc<dyn synapse_storage::user::UserStore>,
        metrics: Arc<MetricsCollector>,
        performance: &PerformanceConfig,
        sticky_event_storage: Option<Arc<synapse_storage::sticky_event::StickyEventStorage>>,
    ) -> Self {
        let connection_tracker = moka::sync::Cache::builder()
            .max_capacity(MAX_TRACKED_CONNECTIONS)
            .time_to_idle(std::time::Duration::from_millis(CONNECTION_TTL_MS as u64))
            .build();
        let txn_id_cache = moka::future::Cache::builder()
            .max_capacity(MAX_TXN_ID_CACHE_ENTRIES)
            .time_to_live(std::time::Duration::from_millis(TXN_ID_CACHE_TTL_MS))
            .build();
        Self {
            storage,
            cache,
            event_reader,
            device_key_storage,
            typing_service,
            presence_storage,
            member_storage,
            device_storage,
            to_device_storage,
            user_storage,
            sticky_event_storage,
            connection_tracker: Arc::new(connection_tracker),
            reconcile_locks: Arc::new(dashmap::DashMap::new()),
            txn_id_cache: Arc::new(txn_id_cache),
            metrics,
            latency_threshold_ms: performance.sliding_sync_latency_threshold_ms,
            event_notifier: None,
        }
    }

    /// Attaches the event notifier that powers long-polling.
    ///
    /// Without it an idle incremental sync still waits, but only on a timer —
    /// new events are not delivered until the wait elapses. Production wiring
    /// must call this; tests and benchmarks may omit it.
    #[must_use]
    pub fn with_event_notifier(mut self, event_notifier: crate::event_notifier::EventNotifier) -> Self {
        self.event_notifier = Some(event_notifier);
        self
    }

    /// 3-R3: 失败计数。reconcile/GC 是 best-effort 路径，失败不能只留在日志里。
    pub(super) fn increment_counter(&self, name: &str) {
        if let Some(counter) = self.metrics.get_counter(name) {
            counter.inc();
        } else {
            self.metrics.register_counter(name.to_string()).inc();
        }
    }

    /// Returns the configured sliding sync latency threshold in milliseconds.
    pub fn latency_threshold_ms(&self) -> u64 {
        self.latency_threshold_ms
    }

    /// Returns the current p95 sliding sync response latency in milliseconds,
    /// or `None` if no observations have been recorded yet. Used by the
    /// performance rollback gate to detect regressions.
    pub fn sync_latency_p95_ms(&self) -> Option<f64> {
        self.metrics
            .get_histogram(SLIDING_SYNC_LATENCY_HISTOGRAM)
            .and_then(|h| h.get_percentile(95.0).ok())
            .filter(|v| *v > 0.0)
    }

    /// Returns the total number of sliding sync requests that exceeded the
    /// configured latency threshold since startup.
    pub fn slow_sync_request_count(&self) -> u64 {
        self.metrics.get_counter(SLIDING_SYNC_SLOW_REQUESTS_COUNTER).map_or(0, |c| c.get())
    }
}
