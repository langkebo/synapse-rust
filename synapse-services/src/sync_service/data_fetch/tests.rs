use super::*;
use crate::sync_service::types::SyncServiceDeps;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use synapse_storage::account_data::AccountDataStoreApi;
use synapse_storage::device::{Device, DeviceListStoreApi};
use synapse_storage::presence::PresenceStoreApi;
use synapse_storage::test_mocks::InMemoryDeviceListStore;

/// [`AccountDataStoreApi`] test double that counts how many times
/// `list_account_data` is called, delegating every method to an inner
/// [`InMemoryAccountDataStore`]. Used to prove OPT-015-b caches
/// account data so two `/sync` calls hit storage only once.
#[derive(Debug)]
struct CountingAccountDataStore {
    inner: synapse_storage::test_mocks::InMemoryAccountDataStore,
    list_calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl synapse_storage::account_data::AccountDataStoreApi for CountingAccountDataStore {
    async fn list_account_data(
        &self,
        user_id: &str,
    ) -> Result<Vec<synapse_storage::account_data::AccountDataRecord>, ApiError> {
        self.list_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.list_account_data(user_id).await
    }

    async fn get_account_data_content(
        &self,
        user_id: &str,
        data_type: &str,
    ) -> Result<Option<serde_json::Value>, ApiError> {
        self.inner.get_account_data_content(user_id, data_type).await
    }

    async fn delete_account_data(&self, user_id: &str, data_type: &str) -> Result<bool, ApiError> {
        self.inner.delete_account_data(user_id, data_type).await
    }

    async fn upsert_account_data(
        &self,
        user_id: &str,
        data_type: &str,
        content: serde_json::Value,
    ) -> Result<(), ApiError> {
        self.inner.upsert_account_data(user_id, data_type, content).await
    }
}

/// Builds a [`SyncService`] over in-memory account-data and member stores
/// plus a lazy pool for other storages, plus an in-memory cache.
fn sync_service_with_account_data_store(
    account_data_store: Arc<dyn synapse_storage::account_data::AccountDataStoreApi>,
) -> SyncService {
    let pool: Arc<sqlx::PgPool> = Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://synapse:synapse@localhost/synapse")
            .expect("lazy pool"),
    );
    let cache = Arc::new(synapse_cache::CacheManager::new(&synapse_cache::CacheConfig::default()));

    // Use in-memory member store so get_joined_rooms works without a real DB.
    let member_store: Arc<dyn synapse_storage::membership::MemberStoreApi> =
        Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());

    SyncService::from_deps(SyncServiceDeps {
        presence_storage: Arc::new(synapse_storage::presence::PresenceStorage::new(pool.clone(), cache.clone())),
        member_storage: member_store,
        event_reader: Arc::new(synapse_storage::event::EventStorage::new(&pool, "localhost".to_string())),
        room_account_data_storage: Arc::new(synapse_storage::room_account_data::RoomAccountDataStorage::new(&pool)),
        account_data_storage: account_data_store,
        filter_storage: Arc::new(synapse_storage::filter::FilterStorage::new(&pool)),
        device_storage: Arc::new(synapse_storage::test_mocks::InMemoryDeviceListStore::new()),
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
async fn account_data_events_are_cached_after_first_read() {
    let calls = Arc::new(AtomicUsize::new(0));
    let inner = synapse_storage::test_mocks::InMemoryAccountDataStore::new();

    // Seed one account-data row so the output is non-empty.
    inner
        .upsert_account_data(
            "@alice:localhost",
            "m.direct",
            serde_json::json!({"@bob:localhost": ["!room1:localhost"]}),
        )
        .await
        .expect("seed account data");

    let account_data_store: Arc<dyn synapse_storage::account_data::AccountDataStoreApi> =
        Arc::new(CountingAccountDataStore { inner, list_calls: calls.clone() });

    let sync = sync_service_with_account_data_store(account_data_store);

    let first = sync.get_account_data_events("@alice:localhost").await.expect("first call");
    let second = sync.get_account_data_events("@alice:localhost").await.expect("second call");

    assert_eq!(first, second, "both calls must return the same account data");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "account data must be read from storage exactly once across two syncs",);
}

/// [`DeviceListStoreApi`] test double that counts how many times the GLOBAL
/// device-list max stream id is read, delegating every other method to an
/// inner [`InMemoryDeviceListStore`]. Used to prove OPT-015-c caches the
/// max stream id so two `/sync` calls hit storage only once.
struct CountingDeviceListStore {
    inner: InMemoryDeviceListStore,
    max_stream_id_calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl DeviceListStoreApi for CountingDeviceListStore {
    async fn get_max_device_list_stream_id(&self) -> Result<i64, sqlx::Error> {
        self.max_stream_id_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.get_max_device_list_stream_id().await
    }

    async fn record_device_list_change(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        change_type: &str,
    ) -> Result<i64, sqlx::Error> {
        self.inner.record_device_list_change(user_id, device_id, change_type).await
    }

    async fn create_device(
        &self,
        device_id: &str,
        user_id: &str,
        display_name: Option<&str>,
    ) -> Result<Device, sqlx::Error> {
        self.inner.create_device(device_id, user_id, display_name).await
    }

    async fn delete_device(&self, user_id: &str, device_id: &str) -> Result<(), sqlx::Error> {
        self.inner.delete_device(user_id, device_id).await
    }

    async fn get_user_devices(&self, user_id: &str) -> Result<Vec<Device>, sqlx::Error> {
        self.inner.get_user_devices(user_id).await
    }

    async fn get_device(&self, user_id: &str, device_id: &str) -> Result<Option<Device>, sqlx::Error> {
        self.inner.get_device(user_id, device_id).await
    }

    async fn get_devices_by_id(&self, device_id: &str) -> Result<Vec<Device>, sqlx::Error> {
        self.inner.get_devices_by_id(device_id).await
    }

    async fn update_user_device_display_name(
        &self,
        user_id: &str,
        device_id: &str,
        display_name: &str,
    ) -> Result<u64, sqlx::Error> {
        self.inner.update_user_device_display_name(user_id, device_id, display_name).await
    }

    async fn get_max_device_list_stream_id_for_user(&self, user_id: &str) -> Result<i64, sqlx::Error> {
        self.inner.get_max_device_list_stream_id_for_user(user_id).await
    }

    async fn get_device_list_changed_users(
        &self,
        from: i64,
        to: i64,
        requester_id: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        self.inner.get_device_list_changed_users(from, to, requester_id).await
    }

    async fn get_device_list_left_users(
        &self,
        from: i64,
        to: i64,
        requester_id: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        self.inner.get_device_list_left_users(from, to, requester_id).await
    }

    async fn get_users_devices_batch(&self, users: &[String]) -> Result<HashMap<String, Vec<Device>>, sqlx::Error> {
        self.inner.get_users_devices_batch(users).await
    }

    async fn get_device_list_changes(
        &self,
        since: i64,
        to: i64,
        users: &[String],
    ) -> Result<Vec<(String, Option<String>, String, i64)>, sqlx::Error> {
        self.inner.get_device_list_changes(since, to, users).await
    }

    async fn get_devices_by_user_device_pairs(
        &self,
        user_ids: &[&str],
        device_ids: &[&str],
    ) -> Result<Vec<(String, String, Option<String>, Option<i64>)>, sqlx::Error> {
        self.inner.get_devices_by_user_device_pairs(user_ids, device_ids).await
    }

    async fn filter_existing_users(&self, users: &[String]) -> Result<Vec<String>, sqlx::Error> {
        self.inner.filter_existing_users(users).await
    }

    async fn has_device_list_updates_since(&self, since_stream_id: i64) -> Result<bool, sqlx::Error> {
        self.inner.has_device_list_updates_since(since_stream_id).await
    }

    async fn get_device_lists_since_with_shared_rooms(
        &self,
        since_stream_id: i64,
        exclude_user_id: &str,
    ) -> Result<(Vec<String>, Vec<String>), sqlx::Error> {
        self.inner.get_device_lists_since_with_shared_rooms(since_stream_id, exclude_user_id).await
    }

    async fn get_lazy_loaded_members(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
    ) -> Result<Vec<synapse_storage::device::LazyLoadedMemberRow>, sqlx::Error> {
        self.inner.get_lazy_loaded_members(user_id, device_id, room_id).await
    }

    async fn upsert_lazy_loaded_members(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        members: &[synapse_storage::device::LazyLoadedMemberRow],
    ) -> Result<u64, sqlx::Error> {
        self.inner.upsert_lazy_loaded_members(user_id, device_id, room_id, members).await
    }

    async fn delete_user_devices_batch(&self, user_id: &str, device_ids: &[String]) -> Result<u64, sqlx::Error> {
        self.inner.delete_user_devices_batch(user_id, device_ids).await
    }

    async fn get_device_by_id(&self, device_id: &str) -> Result<Option<Device>, sqlx::Error> {
        self.inner.get_device_by_id(device_id).await
    }

    async fn delete_device_returning_count(&self, user_id: &str, device_id: &str) -> Result<u64, sqlx::Error> {
        self.inner.delete_device_returning_count(user_id, device_id).await
    }

    async fn delete_all_devices(&self, user_id: &str) -> Result<(), sqlx::Error> {
        self.inner.delete_all_devices(user_id).await
    }

    async fn get_device_count(&self, user_id: &str) -> Result<i64, sqlx::Error> {
        self.inner.get_device_count(user_id).await
    }
}

/// Builds a [`SyncService`] over a lazily-connected pool (never queried in
/// this test because `since` is `None`) plus an in-memory cache and the
/// supplied counting device store. Mirrors the helper in `filter.rs`.
fn sync_service_with_device_store(device_store: Arc<dyn DeviceListStoreApi>) -> SyncService {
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
        filter_storage: Arc::new(synapse_storage::filter::FilterStorage::new(&pool)),
        device_storage: device_store,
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
async fn device_list_max_stream_id_is_cached_after_first_read() {
    let calls = Arc::new(AtomicUsize::new(0));
    let inner = InMemoryDeviceListStore::new();
    // Bump the in-memory stream position so the cached value is non-zero.
    inner.create_device("DEV1", "@bob:localhost", None).await.expect("seed device");

    let device_store: Arc<dyn DeviceListStoreApi> =
        Arc::new(CountingDeviceListStore { inner, max_stream_id_calls: calls.clone() });

    let sync = sync_service_with_device_store(device_store);

    // `since = None` keeps the left-user path from touching other storages,
    // so only the device store is exercised on the lazy pool.
    let (_first, first_max) = sync.get_device_lists("@alice:localhost", &None).await.expect("first call");
    let (_second, second_max) = sync.get_device_lists("@alice:localhost", &None).await.expect("second call");

    assert_eq!(first_max, second_max, "both calls must return the same max stream id");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the global device-list max stream id must be read from storage exactly once across two syncs",
    );
}

// ── ISSUE-01: presence 扇出（共享房间 + 显式订阅 + 增量去重） ──────────

fn joined_member(room_id: &str, user_id: &str) -> synapse_storage::membership::RoomMember {
    synapse_storage::membership::RoomMember {
        room_id: room_id.to_string(),
        user_id: user_id.to_string(),
        sender: None,
        membership: "join".to_string(),
        event_id: None,
        event_type: None,
        display_name: None,
        avatar_url: None,
        is_banned: None,
        invite_token: None,
        updated_ts: None,
        joined_ts: None,
        left_ts: None,
        reason: None,
        banned_by: None,
        ban_reason: None,
        banned_ts: None,
        join_reason: None,
    }
}

fn sync_service_with_presence_and_members(
    presence_store: Arc<dyn synapse_storage::presence::PresenceStoreApi>,
    member_store: Arc<dyn synapse_storage::membership::MemberStoreApi>,
) -> SyncService {
    let pool: Arc<sqlx::PgPool> = Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://synapse:synapse@localhost/synapse")
            .expect("lazy pool"),
    );
    let cache = Arc::new(synapse_cache::CacheManager::new(&synapse_cache::CacheConfig::default()));

    SyncService::from_deps(SyncServiceDeps {
        presence_storage: presence_store,
        member_storage: member_store,
        event_reader: Arc::new(synapse_storage::event::EventStorage::new(&pool, "localhost".to_string())),
        room_account_data_storage: Arc::new(synapse_storage::room_account_data::RoomAccountDataStorage::new(&pool)),
        account_data_storage: Arc::new(synapse_storage::account_data::AccountDataStorage::new(&pool)),
        filter_storage: Arc::new(synapse_storage::filter::FilterStorage::new(&pool)),
        device_storage: Arc::new(synapse_storage::test_mocks::InMemoryDeviceListStore::new()),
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
async fn presence_events_include_shared_room_users_on_initial_sync() {
    let presence = Arc::new(synapse_storage::test_mocks::InMemoryPresenceStore::new());
    presence.set_presence("@alice:localhost", "online", None).await.unwrap();
    presence.set_presence("@bob:localhost", "online", Some("hi")).await.unwrap();
    // carol 不与 alice 共享房间，不应出现
    presence.set_presence("@carol:localhost", "online", None).await.unwrap();

    let member = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());
    member
        .seed_members(vec![
            joined_member("!r1:localhost", "@alice:localhost"),
            joined_member("!r1:localhost", "@bob:localhost"),
        ])
        .await;

    let sync = sync_service_with_presence_and_members(presence, member);
    let events = sync.get_presence_events("@alice:localhost", &None).await.expect("presence events");

    let senders: HashSet<&str> = events.iter().filter_map(|e| e["sender"].as_str()).collect();
    assert!(senders.contains("@alice:localhost"), "own presence must be included: {senders:?}");
    assert!(senders.contains("@bob:localhost"), "shared-room user presence must be included: {senders:?}");
    assert!(!senders.contains("@carol:localhost"), "non-shared user must not leak: {senders:?}");
    for e in &events {
        assert_eq!(e["type"], "m.presence");
        // 契约对齐：m.presence 的 content 必须携带 user_id，SDK 依赖它
        // 提取归属用户（而非 sender）。
        let sender = e["sender"].as_str().expect("presence event has sender");
        assert_eq!(e["content"]["user_id"], sender, "presence content must carry user_id");
    }
}

#[tokio::test]
async fn presence_events_include_explicit_subscriptions() {
    let presence = Arc::new(synapse_storage::test_mocks::InMemoryPresenceStore::new());
    presence.set_presence("@alice:localhost", "online", None).await.unwrap();
    presence.set_presence("@dave:localhost", "away", None).await.unwrap();
    presence.add_subscription("@alice:localhost", "@dave:localhost").await.unwrap();

    let member = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());
    // dave 与 alice 无共享房间，仅靠订阅关系可见
    member.seed_members(vec![joined_member("!r1:localhost", "@alice:localhost")]).await;

    let sync = sync_service_with_presence_and_members(presence, member);
    let events = sync.get_presence_events("@alice:localhost", &None).await.expect("presence events");

    let senders: HashSet<&str> = events.iter().filter_map(|e| e["sender"].as_str()).collect();
    assert!(senders.contains("@dave:localhost"), "subscribed user presence must be included: {senders:?}");
}

#[tokio::test]
async fn presence_events_incremental_dedups_unchanged_and_emits_changes() {
    let presence = Arc::new(synapse_storage::test_mocks::InMemoryPresenceStore::new());
    presence.set_presence("@alice:localhost", "online", None).await.unwrap();
    presence.set_presence("@bob:localhost", "online", None).await.unwrap();

    let member = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());
    member
        .seed_members(vec![
            joined_member("!r1:localhost", "@alice:localhost"),
            joined_member("!r1:localhost", "@bob:localhost"),
        ])
        .await;

    let sync = sync_service_with_presence_and_members(presence.clone(), member);
    let since = Some(SyncToken::parse("s100").expect("valid sync token"));

    // 第一次增量（缓存冷）：全量下发
    let first = sync.get_presence_events("@alice:localhost", &since).await.expect("first incremental");
    assert_eq!(first.len(), 2, "cold cache must fan out all targets");

    // 第二次增量（无变化）：不下发
    let second = sync.get_presence_events("@alice:localhost", &since).await.expect("second incremental");
    assert!(second.is_empty(), "unchanged presence must be deduped, got {second:?}");

    // bob 下线后：只下发 bob
    presence.set_presence("@bob:localhost", "offline", None).await.unwrap();
    let third = sync.get_presence_events("@alice:localhost", &since).await.expect("third incremental");
    assert_eq!(third.len(), 1, "only the changed target must be emitted: {third:?}");
    assert_eq!(third[0]["sender"], "@bob:localhost");
    assert_eq!(third[0]["content"]["presence"], "offline");

    // 初始 sync（since=None）永远全量，不受去重缓存影响
    let initial = sync.get_presence_events("@alice:localhost", &None).await.expect("initial sync");
    assert_eq!(initial.len(), 2, "initial sync must bypass dedup and send all");
}

/// BE-11: `/sync` may refresh `presence`, but must never clear `status_msg`.
#[tokio::test]
async fn sync_update_presence_preserves_status_msg() {
    let presence = Arc::new(synapse_storage::test_mocks::InMemoryPresenceStore::new());
    presence.set_presence("@alice:localhost", "away", Some("busy coding")).await.unwrap();

    let member = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());
    let sync = sync_service_with_presence_and_members(presence.clone(), member);

    sync.update_presence("@alice:localhost", "online").await.expect("update_presence");

    let (presence_state, status_msg, _) = presence
        .get_presence_with_meta("@alice:localhost")
        .await
        .expect("get_presence_with_meta")
        .expect("presence row must exist");
    assert_eq!(presence_state, "online", "sync must still refresh the presence state");
    assert_eq!(status_msg.as_deref(), Some("busy coding"), "BE-11: /sync must not wipe status_msg");
}

/// BE-11: touching presence for a user with no row yet still creates it.
#[tokio::test]
async fn sync_update_presence_creates_row_when_absent() {
    let presence = Arc::new(synapse_storage::test_mocks::InMemoryPresenceStore::new());
    let member = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());
    let sync = sync_service_with_presence_and_members(presence.clone(), member);

    sync.update_presence("@newbie:localhost", "online").await.expect("update_presence");

    let (presence_state, status_msg, _) = presence
        .get_presence_with_meta("@newbie:localhost")
        .await
        .expect("get_presence_with_meta")
        .expect("touch must create the presence row");
    assert_eq!(presence_state, "online");
    assert!(status_msg.is_none(), "a fresh row has no status message");
}

/// BUS-02: presence fan-out must be bounded, and explicit subscriptions must be
/// selected before shared-room users so a mega-room cannot evict them.
#[tokio::test]
async fn presence_fanout_is_bounded_and_subscriptions_win_the_budget() {
    let presence = Arc::new(synapse_storage::test_mocks::InMemoryPresenceStore::new());
    presence.add_subscription("@alice:localhost", "@subscribed:localhost").await.unwrap();

    let member = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());
    let mut members = vec![joined_member("!big:localhost", "@alice:localhost")];
    for i in 0..(PRESENCE_FANOUT_LIMIT + 50) {
        members.push(joined_member("!big:localhost", &format!("@u{i}:localhost")));
    }
    member.seed_members(members).await;

    let sync = sync_service_with_presence_and_members(presence, member);
    let targets = sync.presence_fanout_targets("@alice:localhost").await.expect("fan-out targets");

    assert!(targets.len() <= PRESENCE_FANOUT_LIMIT, "fan-out must not exceed the ceiling, got {}", targets.len());
    assert!(targets.iter().any(|u| u == "@alice:localhost"), "the caller is always included");
    assert!(
        targets.iter().any(|u| u == "@subscribed:localhost"),
        "explicit subscriptions must be kept before shared-room users"
    );
}

/// 3-R1: presence 快照查询失败必须计数，本轮降级为空且不让 /sync 失败。
#[tokio::test]
async fn presence_snapshot_failure_is_counted_and_degrades_to_empty() {
    let presence = Arc::new(synapse_storage::test_mocks::InMemoryPresenceStore::new());
    presence.set_presence("@alice:localhost", "online", None).await.unwrap();
    presence.fail_snapshots();

    let member = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());
    member.seed_members(vec![joined_member("!r1:localhost", "@alice:localhost")]).await;

    let sync = sync_service_with_presence_and_members(presence, member);
    let events = sync.get_presence_events("@alice:localhost", &None).await.expect("best-effort");
    assert!(events.is_empty(), "snapshot failure must degrade to no presence, got {events:?}");

    let counter = sync
        .metrics
        .get_counter(crate::sync_service::metrics::SYNC_PRESENCE_SNAPSHOT_FAILURES)
        .expect("snapshot failure counter must be registered");
    assert!(counter.get() >= 1);
}

/// 3-R2: 目标查询失败时降级结果不得写入 60s 缓存，且每次失败都要计数。
#[tokio::test]
async fn presence_target_failure_is_not_cached_and_is_counted_each_time() {
    let presence = Arc::new(synapse_storage::test_mocks::InMemoryPresenceStore::new());
    presence.fail_subscriptions();

    let member = Arc::new(synapse_storage::test_mocks::InMemoryMemberStore::new());
    member.seed_members(vec![joined_member("!r1:localhost", "@alice:localhost")]).await;

    let sync = sync_service_with_presence_and_members(presence, member);
    let first = sync.presence_fanout_targets("@alice:localhost").await.expect("first targets");
    let second = sync.presence_fanout_targets("@alice:localhost").await.expect("second targets");
    assert_eq!(first, vec!["@alice:localhost".to_string()]);
    assert_eq!(second, vec!["@alice:localhost".to_string()]);

    let counter = sync
        .metrics
        .get_counter(crate::sync_service::metrics::SYNC_PRESENCE_TARGETS_FAILURES)
        .expect("target failure counter must be registered");
    assert_eq!(counter.get(), 2, "degraded targets must not be cached across calls");
}
