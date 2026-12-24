use super::lazy_load::LazyLoadedMemberState;
use super::types::*;
use super::SyncService;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use synapse_storage::event::{RoomEvent, StateEvent};
use synapse_storage::UserRoomMembership;

fn sample_room_event(event_id_suffix: &str) -> RoomEvent {
    RoomEvent {
        event_id: format!("$event{event_id_suffix}"),
        room_id: "!room:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: json!({
            "body": "hello",
            "msgtype": "m.text"
        }),
        state_key: None,
        depth: 1,
        origin_server_ts: 1_777_000_000_000,
        processed_ts: 1_777_000_000_000,
        not_before: 0,
        status: None,
        origin: "example.com".to_string(),
        stream_ordering: Some(1),
        redacts: None,
        unsigned: None,
    }
}

fn sample_state_event() -> StateEvent {
    StateEvent {
        event_id: "$state_event:example.com".to_string(),
        room_id: "!room:example.com".to_string(),
        sender: "@sender:example.com".to_string(),
        event_type: Some("m.room.name".to_string()),
        content: json!({ "name": "Test Room" }),
        state_key: Some("".to_string()),
        unsigned: None,
        is_redacted: None,
        origin_server_ts: 1_777_000_000_000,
        depth: Some(5),
        processed_ts: None,
        not_before: None,
        status: None,
        origin: Some("example.com".to_string()),
        user_id: Some("@sender:example.com".to_string()),
        stream_ordering: Some(10),
        prev_events: None,
        auth_events: None,
        signatures: None,
        hashes: None,
    }
}

fn make_member_event(state_key: &str) -> Value {
    json!({
        "type": "m.room.member",
        "state_key": state_key,
        "content": {"membership": "join"},
        "sender": state_key,
        "event_id": format!("$ev_{}", state_key)
    })
}

fn make_non_member_event(event_type: &str) -> Value {
    json!({
        "type": event_type,
        "state_key": "",
        "content": {},
        "sender": "@a:b",
        "event_id": format!("$ev_{}", event_type.replace('.', "_"))
    })
}

/// A state in which the client already holds `members`' memberships, recorded at
/// position 1 with the event ids `make_member_event` assigns.
fn known_members(members: &[&str]) -> LazyLoadedMemberState {
    let mut state = LazyLoadedMemberState::default();
    for member in members {
        state.mark_sent(member, &format!("$ev_{member}"), 1);
    }
    state
}

/// Whether a response handed over `member`'s membership.
fn sent_now_has(sent_now: &[(String, String)], member: &str) -> bool {
    sent_now.iter().any(|(sent, _)| sent == member)
}

fn make_timeline_event(user_id: &str, event_type: &str, state_key: Option<&str>) -> synapse_storage::RoomEvent {
    synapse_storage::RoomEvent {
        event_id: format!("$tl_{}", user_id),
        room_id: "!room1:matrix.org".into(),
        user_id: user_id.into(),
        event_type: event_type.into(),
        content: json!({}),
        state_key: state_key.map(|s| s.to_string()),
        depth: 1,
        origin_server_ts: 1700000000000,
        processed_ts: 1700000001000,
        not_before: 0,
        status: None,
        origin: "matrix.org".into(),
        stream_ordering: Some(1),
        redacts: None,
        unsigned: None,
    }
}

fn make_token(stream_id: i64) -> SyncToken {
    SyncToken {
        stream_id,
        room_id: None,
        event_type: None,
        to_device_stream_id: None,
        device_list_stream_id: None,
        ephemeral_stream_id: None,
    }
}

// ========== S6-D: Event-driven wake-up tests ==========

/// Helper: builds a SyncService wired with an `InMemoryEventStore` and
/// (optionally) an `EventNotifier`, so we can test event-driven long-poll
/// behaviour without a real database.
fn sync_service_for_notifier_test(
    event_store: Arc<synapse_storage::test_mocks::InMemoryEventStore>,
    event_notifier: Option<crate::event_notifier::EventNotifier>,
    sync_poll_interval_ms: u64,
) -> SyncService {
    let pool: Arc<sqlx::PgPool> = Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://synapse:synapse@localhost/synapse")
            .expect("lazy pool"),
    );
    let cache = Arc::new(synapse_cache::CacheManager::new(&synapse_cache::CacheConfig::default()));
    let perf = synapse_common::config::PerformanceConfig { sync_poll_interval_ms, ..Default::default() };

    SyncService::from_deps(SyncServiceDeps {
        presence_storage: Arc::new(synapse_storage::test_mocks::InMemoryPresenceStore::new()),
        member_storage: Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new()),
        event_reader: event_store as Arc<dyn synapse_storage::event::EventReader>,
        // Was `RoomAccountDataStorage::new(&pool)` over the lazy pool above. That
        // made these tests depend on a *real* database reachable at
        // `postgres://synapse:synapse@localhost/synapse` — a hardcoded URL with no
        // `TEST_DATABASE_URL` override, so it only worked on a machine that happened
        // to match. Everywhere else it failed with `Failed to get room account data`,
        // and because the error mapper dropped the cause, the real reason was
        // invisible. `build_room_sync` only *reads* room account data, and this
        // in-memory store is already used for exactly that in `account_data_service`.
        room_account_data_storage: Arc::new(synapse_storage::test_mocks::InMemoryRoomAccountDataStore::new()),
        account_data_storage: Arc::new(synapse_storage::test_mocks::InMemoryAccountDataStore::new()),
        filter_storage: Arc::new(synapse_storage::filter::FilterStorage::new(&pool)),
        device_storage: Arc::new(synapse_storage::test_mocks::InMemoryDeviceListStore::new()),
        device_key_storage: Arc::new(synapse_e2ee::device_keys::DeviceKeyStorage::new(&pool))
            as Arc<dyn synapse_e2ee::device_keys::DeviceKeyStoreApi>,
        key_rotation_storage: synapse_e2ee::key_rotation::KeyRotationStorage::new(pool.clone()),
        to_device_storage: synapse_e2ee::to_device::ToDeviceStorage::new(&pool),
        metrics: Arc::new(synapse_common::MetricsCollector::new()),
        performance: perf,
        cache,
        event_notifier,
        sticky_event_storage: None,
        push_storage: None,
        msc4210_enabled: true,
        msc4075_enabled: false,
    })
}

mod part1;
mod part2;
mod part3;
mod part4;
mod part5;
mod part6;
