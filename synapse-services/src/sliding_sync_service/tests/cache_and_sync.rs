//! room-state 缓存 / txn_id 幂等 / S12 / S11 / 连接缓存清理用例。

use super::*;

// ── Room-state cache tests (OPT-015-d) ──────────────────────────

/// Build a `SlidingSyncService` with an in-memory event store so that
/// `get_state_events` is backed by a controllable fake rather than Postgres.
fn create_cached_test_service(event_store: Arc<InMemoryEventStore>) -> SlidingSyncService {
    let pool = Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_millis(250))
            .connect_lazy("postgres://localhost/test")
            .unwrap(),
    );
    let user_storage = Arc::new(FakeUserStore::new());
    SlidingSyncService {
        storage: Arc::new(SlidingSyncStorage::new(pool.clone())),
        cache: Arc::new(CacheManager::new(&synapse_cache::CacheConfig::default())),
        event_reader: event_store as Arc<dyn synapse_storage::event::EventReader>,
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

#[tokio::test]
async fn room_state_cache_hit_avoids_storage() {
    let event_store = Arc::new(InMemoryEventStore::new());
    let svc = create_cached_test_service(event_store.clone());

    let room_id = "!test:example.com";

    // First call — no state events in store, populates cache with empty vec.
    let result1 =
        svc.build_required_state_events(room_id, Some(&vec![vec!["*".to_string(), "*".to_string()]])).await.unwrap();
    assert!(result1.is_empty(), "first call should return empty");

    // Inject a state event into the store AFTER the cache was populated.
    let _ = event_store
        .create_event(synapse_storage::event::CreateEventParams {
            event_id: "$ev1:example.com".to_string(),
            room_id: room_id.to_string(),
            user_id: "@alice:example.com".to_string(),
            event_type: "m.room.name".to_string(),
            content: serde_json::json!({"name": "CachedRoom"}),
            state_key: Some("".to_string()),
            origin_server_ts: 1000,
            redacts: None,
        })
        .await
        .unwrap();

    // Second call — should hit cache and return empty, NOT the newly added event.
    let result2 =
        svc.build_required_state_events(room_id, Some(&vec![vec!["*".to_string(), "*".to_string()]])).await.unwrap();

    assert!(
        result2.is_empty(),
        "second call should return cached empty vec, NOT the new state event. Found {} event(s)",
        result2.len()
    );
}

#[tokio::test]
async fn room_state_cache_invalidation_clears_on_write() {
    let event_store = Arc::new(InMemoryEventStore::new());
    let svc = create_cached_test_service(event_store.clone());

    let room_id = "!test:example.com";

    // First call — caches empty state for the room.
    let _ =
        svc.build_required_state_events(room_id, Some(&vec![vec!["*".to_string(), "*".to_string()]])).await.unwrap();

    // Inject a state event into the store.
    let _ = event_store
        .create_event(synapse_storage::event::CreateEventParams {
            event_id: "$ev2:example.com".to_string(),
            room_id: room_id.to_string(),
            user_id: "@bob:example.com".to_string(),
            event_type: "m.room.name".to_string(),
            content: serde_json::json!({"name": "FreshRoom"}),
            state_key: Some("".to_string()),
            origin_server_ts: 2000,
            redacts: None,
        })
        .await
        .unwrap();

    // Manually invalidate the cache (simulating what a state-event write does).
    crate::room_state_cache::invalidate_room_state(&svc.cache, room_id).await;

    // Third call — cache miss → should return the newly added event from storage.
    let result =
        svc.build_required_state_events(room_id, Some(&vec![vec!["*".to_string(), "*".to_string()]])).await.unwrap();

    assert!(!result.is_empty(), "after invalidation, should return fresh state from storage");
    assert_eq!(result.len(), 1, "should return exactly one state event");
    let name = result[0].get("content").and_then(|c| c.get("name")).and_then(|n| n.as_str());
    assert_eq!(name, Some("FreshRoom"), "should return the newly added event, not cached empty");
}

/// PERF-12: the batch cache path fills `room_state:*` under the same key as the
/// single-room path, serves cached values on a hit, and a state-write
/// invalidation only refetches the invalidated room.
#[tokio::test]
async fn cached_room_states_batch_shares_cache_and_refetches_only_invalidated() {
    let event_store = Arc::new(InMemoryEventStore::new());
    let svc = create_cached_test_service(event_store.clone());
    let room_a = "!batch_cache_a:example.com";
    let room_b = "!batch_cache_b:example.com";

    let add_state = |room_id: &'static str, event_id: &'static str, name: &'static str| {
        let event_store = event_store.clone();
        async move {
            event_store
                .create_event(synapse_storage::event::CreateEventParams {
                    event_id: event_id.to_string(),
                    room_id: room_id.to_string(),
                    user_id: "@alice:example.com".to_string(),
                    event_type: "m.room.name".to_string(),
                    content: serde_json::json!({ "name": name }),
                    state_key: Some(String::new()),
                    origin_server_ts: 1000,
                    redacts: None,
                })
                .await
                .unwrap();
        }
    };
    add_state(room_a, "$a1:example.com", "A1").await;
    add_state(room_b, "$b1:example.com", "B1").await;

    let reader: &dyn synapse_storage::event::EventReader = event_store.as_ref();
    let ids = vec![room_a.to_string(), room_b.to_string(), room_a.to_string()];

    let first = crate::room_state_cache::cached_room_states_batch(&svc.cache, reader, &ids).await.unwrap();
    assert_eq!(first.len(), 2, "duplicate room ids collapse to one entry");
    assert_eq!(first[room_a].len(), 1);
    assert_eq!(first[room_b].len(), 1);

    // Write new state into both rooms, then invalidate only room A.
    add_state(room_a, "$a2:example.com", "A2").await;
    add_state(room_b, "$b2:example.com", "B2").await;
    crate::room_state_cache::invalidate_room_state(&svc.cache, room_a).await;

    let second = crate::room_state_cache::cached_room_states_batch(&svc.cache, reader, &ids).await.unwrap();
    assert_eq!(second[room_a].len(), 2, "invalidated room must be refetched");
    assert_eq!(second[room_b].len(), 1, "non-invalidated room must stay cached");
    assert_eq!(
        second[room_b][0].content.get("name").and_then(|n| n.as_str()),
        Some("B1"),
        "cached entry must be the pre-write value"
    );

    // The single-room path reads the exact same cache entry the batch path wrote.
    let single = crate::room_state_cache::cached_room_state(&svc.cache, reader, room_b).await.unwrap();
    assert_eq!(single.len(), 1, "single-room path must reuse the batch cache entry");
    assert_eq!(single[0].content.get("name").and_then(|n| n.as_str()), Some("B1"));
}

// ── MSC4186: txn_id idempotency ─────────────────────────────────────
//
// MSC4186 §6.1: When a request includes `txn_id`, the server MUST cache
// the response and return the cached body for subsequent requests with
// the same `txn_id` (e.g., client retries). The cache is keyed by
// `(user_id, device_id, txn_id)` to prevent cross-user leakage and is
// bounded with a TTL to avoid unbounded growth.

#[tokio::test]
async fn test_txn_id_returns_cached_response_on_retry() {
    let service = create_test_service();
    let user_id = "@alice:example.com";
    let device_id = "DEV1";
    let txn_id = "txn-12345";

    // Seed the txn_id cache with a known response.
    let cached_response = SlidingSyncResponse {
        pos: "cached-pos-999".to_string(),
        conn_id: Some("conn-1".to_string()),
        lists: serde_json::json!({"list1": {"count": 5}}),
        rooms: serde_json::json!({"!room:example.com": {}}),
        extensions: None,
    };
    service
        .txn_id_cache
        .insert(SlidingSyncService::txn_id_cache_key(user_id, device_id, txn_id), cached_response.clone())
        .await;

    // Issue a sync request with the same txn_id — should hit cache and return early,
    // bypassing sync_inner entirely (which would otherwise fail due to lazy-connect pool).
    let request = SlidingSyncRequest {
        conn_id: Some("conn-1".to_string()),
        lists: HashMap::new(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: Some(txn_id.to_string()),
    };

    let response = service.sync(user_id, device_id, request).await.expect("cached sync should succeed");

    assert_eq!(response.pos, "cached-pos-999", "should return cached pos, not a freshly generated one");
    assert_eq!(response.conn_id, Some("conn-1".to_string()));
    assert_eq!(response.lists["list1"]["count"], 5);
}

#[tokio::test]
async fn test_txn_id_cache_isolates_by_user_device() {
    // Cache key for (alice, DEV1, txn-shared) must differ from (bob, DEV1, txn-shared).
    let alice_key = SlidingSyncService::txn_id_cache_key("@alice:example.com", "DEV1", "txn-shared");
    let bob_key = SlidingSyncService::txn_id_cache_key("@bob:example.com", "DEV1", "txn-shared");
    assert_ne!(alice_key, bob_key, "cache keys must isolate by user_id");

    // Cache key must also differ by device_id.
    let alice_dev2_key = SlidingSyncService::txn_id_cache_key("@alice:example.com", "DEV2", "txn-shared");
    assert_ne!(alice_key, alice_dev2_key, "cache keys must isolate by device_id");

    // Cache key must differ by txn_id.
    let alice_other_txn = SlidingSyncService::txn_id_cache_key("@alice:example.com", "DEV1", "txn-other");
    assert_ne!(alice_key, alice_other_txn, "cache keys must isolate by txn_id");
}

#[tokio::test]
async fn test_txn_id_no_cache_lookup_when_txn_id_absent() {
    let service = create_test_service();

    // No txn_id provided — cache lookup must be skipped entirely.
    // The sync call will proceed to sync_inner which fails (lazy-connect pool),
    // proving the cache path was not taken.
    let request = SlidingSyncRequest {
        conn_id: None,
        lists: HashMap::new(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let result = service.sync("@alice:example.com", "DEV1", request).await;
    assert!(result.is_err(), "without txn_id, sync must proceed to storage which fails on lazy-connect pool");
}

// ── S12: initial sync materialization error handling ──────────────

/// Build a `SlidingSyncService` backed by in-memory mocks for both
/// `SlidingSyncStoreApi` and `MemberStoreApi`, so we can test the
/// initial-sync materialization loop without a real database.
fn create_mocked_test_service(
    sync_store: Arc<InMemorySlidingSyncStore>,
    member_store: Arc<synapse_storage::test_mocks::InMemoryMemberStore>,
) -> SlidingSyncService {
    // Same reason as `create_test_service`: the pool points at a server that is
    // not there, and sqlx's default 30s acquire timeout turned each intentional
    // storage failure into 30s of dead waiting.
    let pool = Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_millis(250))
            .connect_lazy("postgres://localhost/test")
            .unwrap(),
    );
    let event_store = Arc::new(InMemoryEventStore::new());
    let user_storage = Arc::new(FakeUserStore::new());
    SlidingSyncService {
        storage: sync_store as Arc<dyn SlidingSyncStoreApi>,
        cache: Arc::new(CacheManager::new(&synapse_cache::CacheConfig::default())),
        event_reader: event_store as Arc<dyn synapse_storage::event::EventReader>,
        device_key_storage: Arc::new(DeviceKeyStorage::new(&pool))
            as Arc<dyn synapse_e2ee::device_keys::DeviceKeyStoreApi>,
        typing_service: Arc::new(crate::typing_service::TypingService::default()),
        presence_storage: Arc::new(PresenceStorage::new(
            pool.clone(),
            Arc::new(CacheManager::new(&synapse_cache::CacheConfig::default())),
        )),
        member_storage: member_store as Arc<dyn synapse_storage::membership::MemberStoreApi>,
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

/// S12: Initial sync must call `materialize_room_from_activity` for each
/// joined room. When materialize succeeds, the room data should be
/// available. This test seeds a joined room and verifies the sync
/// completes without error.
#[tokio::test]
async fn s12_initial_sync_materializes_joined_rooms() {
    let sync_store = Arc::new(InMemorySlidingSyncStore::new());
    let member_store = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());

    // Seed a joined room
    member_store.add_member("!room1:example.com", "@alice:example.com", "join", Some("Alice")).await.unwrap();

    let service = create_mocked_test_service(sync_store.clone(), member_store);

    let request = SlidingSyncRequest {
        conn_id: None,
        lists: HashMap::new(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    // Initial sync should succeed even though the mock store is empty —
    // the materialize call is best-effort.
    let result = service.sync("@alice:example.com", "DEV1", request).await;
    assert!(result.is_ok(), "initial sync must succeed even with empty store: {:?}", result.err());
}

/// S12: When `materialize_room_from_activity` returns an error, the
/// initial sync must NOT crash — the error should be logged and the
/// sync should continue. Previously `let _ =` silently swallowed the
/// error; this test guards that the fix (warn! + continue) remains
/// resilient.
#[tokio::test]
async fn s12_initial_sync_resilient_to_materialize_errors() {
    let sync_store = Arc::new(InMemorySlidingSyncStore::new());
    let member_store = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());

    // Seed a joined room so the materialize loop runs
    member_store.add_member("!room1:example.com", "@alice:example.com", "join", Some("Alice")).await.unwrap();

    // Inject error: materialize_room_from_activity will return Err
    sync_store.set_fail_materialize(true);

    let service = create_mocked_test_service(sync_store, member_store);

    let request = SlidingSyncRequest {
        conn_id: None,
        lists: HashMap::new(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    // Sync must succeed despite materialize failure — errors are logged,
    // not propagated to crash the sync.
    let result = service.sync("@alice:example.com", "DEV1", request).await;
    assert!(result.is_ok(), "initial sync must be resilient to materialize errors: {:?}", result.err());
}

/// 3-R3: reconcile 读取成员关系失败必须计数，且不得把失败当成「新物化房间」。
#[tokio::test]
async fn reconcile_membership_failure_is_counted() {
    let sync_store = Arc::new(InMemorySlidingSyncStore::new());
    sync_store.set_fail_membership_room_ids(true);
    let member_store = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());
    let service = create_mocked_test_service(sync_store, member_store);

    let outcome = service.reconcile_materialized_rooms("@alice:example.com", "DEV1", None).await;
    assert!(outcome.newly_materialized.is_empty(), "failure must not report rooms as newly materialised");
    assert!(!outcome.succeeded, "failure must not allow recording the reconcile throttle marker");

    let counter = service
        .metrics
        .get_counter(crate::sliding_sync_service::SLIDING_SYNC_RECONCILE_FAILURES_COUNTER)
        .expect("reconcile failure counter must be registered");
    assert_eq!(counter.get(), 1);
}

// ── S11: slow-request metrics must exclude idle_wait_ms ────────────

/// S11: A request whose non-idle processing time is below the latency
/// threshold must NOT increment the slow-request counter. This is the
/// core fix — previously the route layer measured wall-clock (including
/// the 30s long-poll park) and counted every healthy long-poll as slow.
#[tokio::test]
async fn s11_fast_request_does_not_increment_slow_counter() {
    let service = create_test_service();
    let threshold = service.latency_threshold_ms();

    // Simulate a request that took 100ms of actual processing (well below
    // the 5000ms default threshold). Even if the request parked for 29s
    // in the idle long-poll, that time was already subtracted by sync().
    service.record_sync_latency_metrics("@alice:example.com", "DEV1", None, 100.0, false);

    // The slow counter must not have been registered (lazy registration
    // only happens when a slow request is detected). If it IS registered,
    // its value must be 0.
    if let Some(slow_counter) = service.metrics.get_counter(SLIDING_SYNC_SLOW_REQUESTS_COUNTER) {
        assert_eq!(slow_counter.get(), 0, "fast request must not trip slow counter");
    }

    // Histogram should still record the observation for p95/p99 reporting.
    let histogram =
        service.metrics.get_histogram(SLIDING_SYNC_LATENCY_HISTOGRAM).expect("latency histogram should be registered");
    assert!(
        histogram.get_percentile(50.0).unwrap_or(0.0) > 0.0,
        "histogram must observe the latency even for fast requests"
    );

    let _ = threshold; // suppress unused warning
}

/// S11: A request whose non-idle processing time meets or exceeds the
/// threshold MUST increment the slow-request counter — this is the
/// performance rollback gate.
#[tokio::test]
async fn s11_slow_request_increments_slow_counter() {
    let service = create_test_service();
    let threshold = service.latency_threshold_ms();

    // Simulate a genuinely slow request: actual processing time = threshold + 1ms.
    service.record_sync_latency_metrics("@alice:example.com", "DEV1", None, threshold as f64 + 1.0, true);

    let slow_counter =
        service.metrics.get_counter(SLIDING_SYNC_SLOW_REQUESTS_COUNTER).expect("slow counter should be registered");
    assert_eq!(slow_counter.get(), 1, "slow request must trip the counter exactly once");

    // A second slow request must increment again (not double-count, not reset).
    service.record_sync_latency_metrics("@alice:example.com", "DEV1", None, threshold as f64 + 500.0, false);
    assert_eq!(slow_counter.get(), 2, "second slow request must increment to 2");
}

/// S11: The slow-request counter is only incremented by the service layer.
/// The route layer must NOT reference the counter name at all (other than
/// in its own source-scan guard test). This test is the service-side
/// complement to the route-layer guard test in `sliding_sync.rs`.
#[test]
fn s11_slow_counter_only_in_service_layer() {
    // Verify the counter name constant is defined in the service module
    // (not in the route module). The route module's test already scans
    // its own source for zero non-test occurrences of the counter name.
    assert_eq!(
        SLIDING_SYNC_SLOW_REQUESTS_COUNTER, "sliding_sync_slow_requests_total",
        "counter name must match the documented metric"
    );
}

// ── W7+ 缓存治理：per-connection 缓存清理 ─────────────────────────
//
// 这一组测试存在的理由（不是锦上添花，是回归防线）：
// `invalidate_connection_cache` 曾只覆盖 3 个前缀，**漏掉 4 个 key**——
// presence / account_data / receipts / e2ee_shared_users 的前缀与已覆盖的
// 三个都不匹配，连接过期后残留到 TTL 才自然过期，移动端频繁重连会持续
// 产生孤儿 key。当初漏掉的根因正是没有任何测试保证"新增 key 被清理覆盖"。
//
// 新增任何 per-connection 缓存键都必须同步登记到清理清单，否则
// `test_invalidate_connection_cache_covers_all_keys` 会失败。

#[tokio::test]
async fn test_invalidate_connection_cache_covers_all_keys() {
    let service = create_test_service();
    let uid = "@alice:example.com";
    let did = "DEVICE1";
    let cid = Some("conn-abc");

    let list_prefix = SlidingSyncService::list_snapshot_cache_key_prefix(uid, did, cid);
    let room_prefix = SlidingSyncService::room_cache_key_prefix(uid, did, cid);

    let keys = vec![
        // ── 前缀类：一个前缀下可能挂多条（多 list / 多 room），各造 2 个变体 ──
        format!("{list_prefix}list0"),
        format!("{list_prefix}list1"),
        format!("{room_prefix}!room0:example.com"),
        format!("{room_prefix}!room1:example.com"),
        SlidingSyncService::e2ee_device_list_stream_cache_key(uid, did, cid),
        // ── 精确类：extensions 去重缓存，一个连接固定一条 ──
        // 这 4 个此前完全不在清理覆盖范围内
        SlidingSyncService::e2ee_shared_users_cache_key(uid, did, cid),
        SlidingSyncService::presence_cache_key(uid, did, cid),
        SlidingSyncService::account_data_cache_key(uid, did, cid),
        SlidingSyncService::receipts_cache_key(uid, did, cid),
    ];

    for k in &keys {
        service.cache.set_raw(k, "payload", 1800).await;
    }
    // 前置条件：所有 key 确实写进去了（否则下面的断言会因"从未写入"而假通过）
    for k in &keys {
        assert!(service.cache.get_local_raw(k).is_some(), "precondition failed: `{k}` was not written");
    }

    service.invalidate_connection_cache(uid, did, cid).await;

    for k in &keys {
        assert!(service.cache.get_local_raw(k).is_none(), "key survived invalidation: `{k}`");
    }
}

/// 清理必须精确到单个连接：同一 user+device 的其它 conn_id、以及不带
/// conn_id 的旧式 key，都不能被误删。
#[tokio::test]
async fn test_invalidate_connection_cache_isolates_other_connections() {
    let service = create_test_service();
    let uid = "@alice:example.com";
    let did = "DEVICE1";

    let victim = SlidingSyncService::presence_cache_key(uid, did, Some("conn-victim"));
    let sibling = SlidingSyncService::presence_cache_key(uid, did, Some("conn-sibling"));
    let legacy = SlidingSyncService::presence_cache_key(uid, did, None);

    for k in [&victim, &sibling, &legacy] {
        service.cache.set_raw(k, "payload", 1800).await;
    }

    service.invalidate_connection_cache(uid, did, Some("conn-victim")).await;

    assert!(service.cache.get_local_raw(&victim).is_none(), "目标连接必须被清理");
    assert!(service.cache.get_local_raw(&sibling).is_some(), "同设备其它连接不得被误删");
    assert!(service.cache.get_local_raw(&legacy).is_some(), "不带 conn_id 的旧式 key 不得被误删");
}
