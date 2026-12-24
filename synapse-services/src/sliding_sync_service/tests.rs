use super::*;
use std::collections::HashMap;
use synapse_e2ee::device_keys::DeviceKeyStorage;
use synapse_storage::device::DeviceStorage;
use synapse_storage::event::EventStorage;
use synapse_storage::membership::RoomMemberStorage;
use synapse_storage::sliding_sync::{SlidingSyncFilters, SlidingSyncListData, SlidingSyncRoom, SlidingSyncStorage};
use synapse_storage::test_mocks::{FakeUserStore, InMemoryEventStore, InMemorySlidingSyncStore};
use synapse_storage::PresenceStorage;

mod cache_and_sync;
mod filters_and_helpers;
mod serialization_and_ops;

pub(super) fn create_test_service() -> SlidingSyncService {
    // This pool points at a server that is not there, on purpose: tests that
    // reach storage must observe a failure. sqlx's default acquire timeout is
    // 30s, and `sync()` acquires the pool several times in sequence (presence,
    // connection GC, joined rooms, token), so the default turned one
    // unreachable host into ~150s and tripped nextest's 120s terminate
    // threshold. Nothing here can ever reach a real database, so a short
    // timeout only removes dead waiting.
    let pool = Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_millis(250))
            .connect_lazy("postgres://localhost/test")
            .unwrap(),
    );
    let event_storage = Arc::new(EventStorage::new(&pool, "localhost".to_string()));
    let user_storage = Arc::new(FakeUserStore::new());
    SlidingSyncService {
        storage: Arc::new(SlidingSyncStorage::new(pool.clone())),
        cache: Arc::new(CacheManager::new(&synapse_cache::CacheConfig::default())),
        event_reader: event_storage,
        device_key_storage: Arc::new(DeviceKeyStorage::new(&pool))
            as Arc<dyn synapse_e2ee::device_keys::DeviceKeyStoreApi>,
        typing_service: Arc::new(crate::typing_service::TypingService::default()),
        presence_storage: Arc::new(PresenceStorage::new(
            pool.clone(),
            Arc::new(CacheManager::new(&synapse_cache::CacheConfig::default())),
        )),
        member_storage: Arc::new(RoomMemberStorage::new(&pool, "localhost")),
        device_storage: Arc::new(DeviceStorage::new(&pool)),
        to_device_storage: ToDeviceStorage::new(&pool),
        user_storage,
        connection_tracker: Arc::new(
            moka::sync::Cache::builder()
                .max_capacity(MAX_TRACKED_CONNECTIONS)
                .time_to_idle(std::time::Duration::from_millis(CONNECTION_TTL_MS as u64))
                .build(),
        ),
        txn_id_cache: Arc::new(
            moka::future::Cache::builder()
                .max_capacity(MAX_TXN_ID_CACHE_ENTRIES)
                .time_to_live(std::time::Duration::from_millis(TXN_ID_CACHE_TTL_MS))
                .build(),
        ),
        reconcile_locks: Arc::new(dashmap::DashMap::new()),
        metrics: Arc::new(MetricsCollector::new()),
        latency_threshold_ms: PerformanceConfig::default().sliding_sync_latency_threshold_ms,
        sticky_event_storage: None,
        event_notifier: None,
    }
}

pub(super) fn make_state_event(event_type: Option<&str>, state_key: Option<&str>) -> synapse_storage::StateEvent {
    synapse_storage::StateEvent {
        event_id: "ev1".to_string(),
        room_id: "!r:ex.com".to_string(),
        sender: "@sender:ex.com".to_string(),
        event_type: event_type.map(str::to_string),
        content: serde_json::Value::Null,
        state_key: state_key.map(str::to_string),
        unsigned: None,
        is_redacted: None,
        origin_server_ts: 1000,
        depth: None,
        processed_ts: None,
        not_before: None,
        status: None,
        origin: Some("ex.com".to_string()),
        user_id: Some("@sender:ex.com".to_string()),
        stream_ordering: Some(1),
        prev_events: None,
        auth_events: None,
        signatures: None,
        hashes: None,
    }
}
