use super::*;

// ── SyncToken parse/encode (types.rs) ───────────────────────────────

#[test]
fn sync_token_parse_simple() {
    let token = SyncToken::parse("s123").unwrap();
    assert_eq!(token.stream_id, 123);
    assert!(token.to_device_stream_id.is_none());
    assert!(token.device_list_stream_id.is_none());
}

#[test]
fn sync_token_parse_with_to_device_and_device_list() {
    let token = SyncToken::parse("s100_200_300").unwrap();
    assert_eq!(token.stream_id, 100);
    assert_eq!(token.to_device_stream_id, Some(200));
    assert_eq!(token.device_list_stream_id, Some(300));
}

#[test]
fn sync_token_parse_no_s_prefix() {
    assert!(SyncToken::parse("123").is_none());
}

#[test]
fn sync_token_parse_empty() {
    assert!(SyncToken::parse("").is_none());
}

#[test]
fn sync_token_parse_invalid() {
    assert!(SyncToken::parse("sabc").is_none());
}

#[test]
fn sync_token_parse_partial_device_ids() {
    assert!(SyncToken::parse("s100_abc").is_none());
}

#[test]
fn sync_token_encode_simple() {
    let token = SyncToken {
        stream_id: 42,
        room_id: None,
        event_type: None,
        to_device_stream_id: None,
        device_list_stream_id: None,
        ephemeral_stream_id: None,
    };
    assert_eq!(token.encode(), "s42");
}

#[test]
fn sync_token_encode_with_device_lists() {
    let token = SyncToken {
        stream_id: 10,
        room_id: None,
        event_type: None,
        to_device_stream_id: Some(20),
        device_list_stream_id: Some(30),
        ephemeral_stream_id: None,
    };
    assert_eq!(token.encode(), "s10_20_30");
}

#[test]
fn sync_token_roundtrip() {
    let original = SyncToken {
        stream_id: 99,
        room_id: None,
        event_type: None,
        to_device_stream_id: Some(55),
        device_list_stream_id: Some(66),
        ephemeral_stream_id: None,
    };
    let encoded = original.encode();
    let parsed = SyncToken::parse(&encoded).unwrap();
    assert_eq!(parsed.stream_id, original.stream_id);
    assert_eq!(parsed.to_device_stream_id, original.to_device_stream_id);
    assert_eq!(parsed.device_list_stream_id, original.device_list_stream_id);
}

#[test]
fn sync_token_roundtrip_simple() {
    let original = SyncToken {
        stream_id: 77,
        room_id: None,
        event_type: None,
        to_device_stream_id: None,
        device_list_stream_id: None,
        ephemeral_stream_id: None,
    };
    let encoded = original.encode();
    let parsed = SyncToken::parse(&encoded).unwrap();
    assert_eq!(parsed.stream_id, original.stream_id);
    assert!(parsed.to_device_stream_id.is_none());
}

// ── aggregate_ephemeral_events ──────────────────────────────────────

#[test]
fn aggregate_ephemeral_deduplicates_m_receipt() {
    let events = vec![
        json!({"type": "m.receipt", "content": {"$event1": {"m.read": {"@a:b": {"ts": 1}}}} }),
        json!({"type": "m.receipt", "content": {"$event2": {"m.read": {"@b:b": {"ts": 2}}}} }),
    ];
    let result = SyncService::aggregate_ephemeral_events(events);
    assert_eq!(result.len(), 1);
    let content = &result[0]["content"];
    assert!(content.get("$event1").is_some());
    assert!(content.get("$event2").is_some());
}

#[test]
fn aggregate_ephemeral_keeps_non_receipt_events() {
    let events = vec![
        json!({"type": "m.receipt", "content": {"!r:a": {"m.read": {"@a:b": {"ts": 1}}}} }),
        json!({"type": "m.typing", "content": {"user_ids": ["@a:b"]}} ),
    ];
    let result = SyncService::aggregate_ephemeral_events(events);
    assert_eq!(result.len(), 2);
    assert_eq!(result[1]["type"], "m.typing");
}

#[test]
fn aggregate_ephemeral_empty_returns_empty() {
    let result = SyncService::aggregate_ephemeral_events(vec![]);
    assert!(result.is_empty());
}

// ── to_device_since / device_list_since ─────────────────────────────

#[test]
fn to_device_since_none_returns_zero() {
    assert_eq!(SyncService::to_device_since_stream_id(&None), 0);
}

#[test]
fn to_device_since_extracts_value() {
    let token = Some(SyncToken {
        stream_id: 10,
        room_id: None,
        event_type: None,
        to_device_stream_id: Some(25),
        device_list_stream_id: None,
        ephemeral_stream_id: None,
    });
    assert_eq!(SyncService::to_device_since_stream_id(&token), 25);
}

#[test]
fn device_list_since_none_returns_zero() {
    assert_eq!(SyncService::device_list_since_stream_id(&None), 0);
}

#[test]
fn device_list_since_extracts_value() {
    let token = Some(SyncToken {
        stream_id: 10,
        room_id: None,
        event_type: None,
        to_device_stream_id: None,
        device_list_stream_id: Some(35),
        ephemeral_stream_id: None,
    });
    assert_eq!(SyncService::device_list_since_stream_id(&token), 35);
}

// ── resolve_sync_response_filter caching (OPT-015-a) ────────────────

/// [`FilterStoreApi`] test double that counts `get_filter` invocations,
/// used to prove that stored sync filters are read from Postgres at most
/// once and served from the cache thereafter.
struct CountingFilterStore {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    filter: synapse_storage::filter::Filter,
}

#[async_trait::async_trait]
impl synapse_storage::filter::FilterStoreApi for CountingFilterStore {
    async fn create_filter(
        &self,
        _request: synapse_storage::filter::CreateFilterRequest,
    ) -> Result<synapse_storage::filter::Filter, synapse_common::error::ApiError> {
        Ok(self.filter.clone())
    }

    async fn get_filter(
        &self,
        user_id: &str,
        filter_id: &str,
    ) -> Result<Option<synapse_storage::filter::Filter>, synapse_common::error::ApiError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if user_id == self.filter.user_id && filter_id == self.filter.filter_id {
            Ok(Some(self.filter.clone()))
        } else {
            Ok(None)
        }
    }

    async fn get_filters_by_user(
        &self,
        _user_id: &str,
    ) -> Result<Vec<synapse_storage::filter::Filter>, synapse_common::error::ApiError> {
        Ok(vec![])
    }

    async fn delete_filter(&self, _user_id: &str, _filter_id: &str) -> Result<bool, synapse_common::error::ApiError> {
        Ok(false)
    }

    async fn delete_filters_by_user(&self, _user_id: &str) -> Result<u64, synapse_common::error::ApiError> {
        Ok(0)
    }
}

/// Builds a [`SyncService`] over a lazily-connected pool (never queried by
/// `resolve_sync_response_filter`) plus an in-memory cache and the supplied
/// filter store. The pool is created with `connect_lazy` so no live
/// database is required.
fn sync_service_with_filter_store(
    filter_store: std::sync::Arc<dyn synapse_storage::filter::FilterStoreApi>,
) -> SyncService {
    use std::sync::Arc;

    let pool: Arc<sqlx::PgPool> = Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://synapse:synapse@localhost/synapse")
            .expect("lazy pool"),
    );
    let cache = Arc::new(synapse_cache::CacheManager::new(&synapse_cache::CacheConfig::default()));

    SyncService::from_deps(SyncServiceDeps {
        presence_storage: Arc::new(synapse_storage::presence::PresenceStorage::new(pool.clone(), cache.clone())),
        member_storage: Arc::new(synapse_storage::membership::RoomMemberStorage::new(&pool, "localhost")),
        event_reader: Arc::new(synapse_storage::event::EventStorage::new(&pool, "localhost".to_string())),
        room_account_data_storage: Arc::new(synapse_storage::room_account_data::RoomAccountDataStorage::new(&pool)),
        account_data_storage: Arc::new(synapse_storage::account_data::AccountDataStorage::new(&pool)),
        filter_storage: filter_store,
        device_storage: Arc::new(synapse_storage::device::DeviceStorage::new(&pool)),
        device_key_storage: Arc::new(synapse_e2ee::device_keys::DeviceKeyStorage::new(&pool))
            as Arc<dyn synapse_e2ee::device_keys::DeviceKeyStoreApi>,
        key_rotation_storage: synapse_e2ee::key_rotation::KeyRotationStorage::new(pool.clone()),
        to_device_storage: synapse_e2ee::to_device::ToDeviceStorage::new(&pool),
        metrics: Arc::new(synapse_common::MetricsCollector::new()),
        performance: synapse_common::config::PerformanceConfig::default(),
        cache,
        event_notifier: None,
        sticky_event_storage: None,
        push_storage: None,
        msc4210_enabled: true,
        msc4075_enabled: false,
    })
}

#[tokio::test]
async fn resolve_sync_filter_is_cached_after_first_read() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let calls = Arc::new(AtomicUsize::new(0));
    let stored = synapse_storage::filter::Filter {
        id: 1,
        user_id: "@alice:localhost".to_string(),
        filter_id: "filterid".to_string(),
        content: serde_json::json!({"room": {"timeline": {"limit": 10}}}),
        created_ts: 0,
    };
    let filter_store: Arc<dyn synapse_storage::filter::FilterStoreApi> =
        Arc::new(CountingFilterStore { calls: calls.clone(), filter: stored });

    let sync = sync_service_with_filter_store(filter_store);

    let first = sync.resolve_sync_response_filter("@alice:localhost", Some("filterid")).await.unwrap();
    let second = sync.resolve_sync_response_filter("@alice:localhost", Some("filterid")).await.unwrap();

    assert!(first.is_some(), "first resolve should return the stored filter");
    assert!(second.is_some(), "second resolve should return the stored filter");

    // Both resolutions must yield an identical filter shape.
    let first_json = serde_json::to_value(&first).unwrap();
    let second_json = serde_json::to_value(&second).unwrap();
    assert_eq!(first_json, second_json, "cached filter must equal the freshly-read one");

    // Storage is hit exactly once; the second read is served from cache.
    assert_eq!(calls.load(Ordering::SeqCst), 1, "second resolve must be served from cache, not storage");
}

#[tokio::test]
async fn resolve_sync_filter_rejects_unknown_filter_id() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    let stored = synapse_storage::filter::Filter {
        id: 1,
        user_id: "@alice:localhost".to_string(),
        filter_id: "filterid".to_string(),
        content: serde_json::json!({"room": {"timeline": {"limit": 10}}}),
        created_ts: 0,
    };
    let filter_store: Arc<dyn synapse_storage::filter::FilterStoreApi> =
        Arc::new(CountingFilterStore { calls: Arc::new(AtomicUsize::new(0)), filter: stored });

    let sync = sync_service_with_filter_store(filter_store);

    // CS-API: `/sync?filter=<id>` naming a filter the user never created is a
    // client error (`404 M_NOT_FOUND`, matching Synapse), not an empty result.
    let err = sync
        .resolve_sync_response_filter("@alice:localhost", Some("does-not-exist"))
        .await
        .expect_err("unknown filter id must be rejected");
    assert!(err.code_is(synapse_common::error::MatrixErrorCode::NotFound), "unexpected errcode: {err:?}");
    assert_eq!(err.http_status(), 404);
}

#[tokio::test]
async fn resolve_sync_filter_treats_empty_filter_id_as_absent() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let calls = Arc::new(AtomicUsize::new(0));
    let stored = synapse_storage::filter::Filter {
        id: 1,
        user_id: "@alice:localhost".to_string(),
        filter_id: "filterid".to_string(),
        content: serde_json::json!({"room": {"timeline": {"limit": 10}}}),
        created_ts: 0,
    };
    let filter_store: Arc<dyn synapse_storage::filter::FilterStoreApi> =
        Arc::new(CountingFilterStore { calls: calls.clone(), filter: stored });

    let sync = sync_service_with_filter_store(filter_store);

    for empty in ["", "   "] {
        let resolved = sync.resolve_sync_response_filter("@alice:localhost", Some(empty)).await.unwrap();
        assert!(resolved.is_none(), "blank filter id {empty:?} must behave like no filter");
    }

    assert_eq!(calls.load(Ordering::SeqCst), 0, "blank filter ids must not hit storage");
}
