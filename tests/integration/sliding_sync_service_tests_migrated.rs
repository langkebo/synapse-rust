#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_e2ee::device_keys::DeviceKeyStorage;
use synapse_e2ee::to_device::ToDeviceStorage;
use synapse_rust::cache::{CacheConfig, CacheManager};
use synapse_rust::config::PerformanceConfig;
use synapse_rust::metrics::MetricsCollector;
use synapse_services::sliding_sync_service::SlidingSyncService;
use synapse_services::typing_service::TypingService;
use synapse_storage::device::DeviceStorage;
use synapse_storage::event::EventStorage;
use synapse_storage::membership::RoomMemberStorage;
use synapse_storage::sliding_sync::{SlidingSyncFilters, SlidingSyncListData, SlidingSyncRequest, SlidingSyncStorage};
use synapse_storage::state_groups::StateGroupStorage;
use synapse_storage::sticky_event::StickyEventStorage;
use synapse_storage::PresenceStorage;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn unique_id() -> u64 {
    TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
}

/// MSC3575 / MSC4186：滑窗的 `rooms` 是**扁平**的 `room_id → 房间对象`，
/// 没有 `/sync` v2 的 `{join, invite, leave}` 信封（见
/// `SlidingSyncService::sync` 里 NEW-17 的注释）。本文件的用例只关心列表里的
/// 房间，因此统一按 `room_id` 直接取。
fn joined_rooms(
    response: &synapse_storage::sliding_sync::SlidingSyncResponse,
) -> &serde_json::Map<String, serde_json::Value> {
    response.rooms.as_object().expect("rooms 必须是扁平的 room_id → 房间对象")
}

fn create_service(pool: &Arc<sqlx::PgPool>) -> SlidingSyncService {
    create_service_with_cache(pool, Arc::new(CacheManager::new(&CacheConfig::default())))
}

fn create_service_with_cache(pool: &Arc<sqlx::PgPool>, cache: Arc<CacheManager>) -> SlidingSyncService {
    create_service_with_optional_sticky(pool, cache, None)
}

/// P2-5：带 MSC4354 置顶存储的服务实例，用于验证 `sticky_events` 扩展。
fn create_service_with_sticky(pool: &Arc<sqlx::PgPool>) -> SlidingSyncService {
    create_service_with_optional_sticky(
        pool,
        Arc::new(CacheManager::new(&CacheConfig::default())),
        Some(Arc::new(StickyEventStorage::new(pool.clone()))),
    )
}

fn create_service_with_optional_sticky(
    pool: &Arc<sqlx::PgPool>,
    cache: Arc<CacheManager>,
    sticky_event_storage: Option<Arc<StickyEventStorage>>,
) -> SlidingSyncService {
    let storage = Arc::new(SlidingSyncStorage::new(pool.clone()));
    let event_storage = Arc::new(EventStorage::new(pool, "localhost".to_string()));
    let typing_service = Arc::new(TypingService::default());
    let presence_storage = Arc::new(PresenceStorage::new(pool.clone(), cache.clone()));
    let member_storage = Arc::new(RoomMemberStorage::new(pool, "localhost"));
    let device_storage = Arc::new(DeviceStorage::new(pool));
    let to_device_storage = ToDeviceStorage::new(pool);
    let metrics = Arc::new(MetricsCollector::new());
    let user_storage: Arc<dyn synapse_storage::user::UserStore> =
        Arc::new(synapse_storage::user::UserStorage::new(pool, cache.clone()));

    SlidingSyncService::new(
        storage,
        cache,
        event_storage,
        Arc::new(DeviceKeyStorage::new(pool)) as Arc<dyn synapse_e2ee::device_keys::DeviceKeyStoreApi>,
        typing_service,
        presence_storage,
        member_storage,
        device_storage,
        to_device_storage,
        user_storage,
        metrics,
        &PerformanceConfig::default(),
        sticky_event_storage,
    )
}

// ── 存储层便捷封装 ────────────────────────────────────────────────────────
// S10/N2 清理后，SlidingSyncService 删除了这些生产无调用方的便捷方法
// （其附带的 invalidate_room_cache 本属永落空空操作）。测试改为直调存储层，
// 语义与被删除的封装一致。

#[allow(clippy::too_many_arguments)]
async fn update_room_state(
    pool: &Arc<sqlx::PgPool>,
    user_id: &str,
    device_id: &str,
    room_id: &str,
    conn_id: Option<&str>,
    bump_stamp: i64,
    highlight_count: i32,
    notification_count: i32,
    is_dm: bool,
    is_encrypted: bool,
    name: Option<&str>,
    avatar: Option<&str>,
) -> Result<(), sqlx::Error> {
    SlidingSyncStorage::new(pool.clone())
        .upsert_room(
            user_id,
            device_id,
            room_id,
            conn_id,
            None,
            bump_stamp,
            highlight_count,
            notification_count,
            is_dm,
            is_encrypted,
            false,
            false,
            name,
            avatar,
            bump_stamp,
        )
        .await
        .map(|_| ())
}

async fn bump_room(
    pool: &Arc<sqlx::PgPool>,
    user_id: &str,
    device_id: &str,
    room_id: &str,
    conn_id: Option<&str>,
    bump_stamp: i64,
) -> Result<(), sqlx::Error> {
    SlidingSyncStorage::new(pool.clone()).bump_room(user_id, device_id, room_id, conn_id, bump_stamp).await
}

async fn update_notification_counts(
    pool: &Arc<sqlx::PgPool>,
    user_id: &str,
    device_id: &str,
    room_id: &str,
    conn_id: Option<&str>,
    highlight_count: i32,
    notification_count: i32,
) -> Result<(), sqlx::Error> {
    SlidingSyncStorage::new(pool.clone())
        .update_notification_counts(user_id, device_id, room_id, conn_id, highlight_count, notification_count)
        .await
}

async fn remove_room(
    pool: &Arc<sqlx::PgPool>,
    user_id: &str,
    device_id: &str,
    room_id: &str,
    conn_id: Option<&str>,
) -> Result<(), sqlx::Error> {
    SlidingSyncStorage::new(pool.clone()).delete_room(user_id, device_id, room_id, conn_id).await
}

/// A4/A1：当前状态读取是 fail-closed 的 —— 房间没有 `state_groups` 记录时，
/// `build_required_state_events` 会直接报错（即使 `required_state` 是空数组）。
/// 需要 timeline / required_state 的用例直接往 `events` 插字面行、绕过了写路径
/// 的播种，因此要像 `scripts/migration/backfill_state_groups.py` 那样补一条记录。
async fn seed_state_group(pool: &Arc<sqlx::PgPool>, room_id: &str, anchor_event_id: &str, suffix: u64) -> i64 {
    StateGroupStorage::new(pool)
        .create_state_group(room_id, anchor_event_id, &format!("hash_p15_{suffix}"), 1000)
        .await
        .expect("create_state_group")
}

#[tokio::test]
async fn test_initial_sync_returns_pos_and_empty_rooms() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@init_{suffix}:localhost");

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let request = SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let response = service.sync(&user_id, "DEV1", request).await.unwrap();

    assert!(!response.pos.is_empty());
    assert!(response.conn_id.is_none());
    assert!(response.rooms.is_object());
}

#[tokio::test]
async fn test_sync_with_conn_id() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@conn_{suffix}:localhost");

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 10]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let request = SlidingSyncRequest {
        conn_id: Some("test_conn".to_string()),
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let response = service.sync(&user_id, "DEV1", request).await.unwrap();

    assert_eq!(response.conn_id, Some("test_conn".to_string()));
}

#[tokio::test]
async fn test_incremental_sync_with_valid_pos() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@incr_{suffix}:localhost");

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let request = SlidingSyncRequest {
        conn_id: None,
        lists: lists.clone(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let first = service.sync(&user_id, "DEV1", request).await.unwrap();

    let incremental = SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: Some(first.pos.clone()),
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let second = service.sync(&user_id, "DEV1", incremental).await.unwrap();
    assert_ne!(second.pos, first.pos);
}

#[tokio::test]
async fn test_incremental_sync_with_invalid_pos_returns_error() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@badpos_{suffix}:localhost");

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let request = SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: Some("999999".to_string()),
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let result = service.sync(&user_id, "DEV1", request).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_b9_consumed_pos_can_be_resumed() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@resume_{suffix}:localhost");

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let make_request = |pos: Option<String>| SlidingSyncRequest {
        conn_id: None,
        lists: lists.clone(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let first = service.sync(&user_id, "DEV1", make_request(None)).await.unwrap();
    let second = service.sync(&user_id, "DEV1", make_request(Some(first.pos.clone()))).await.unwrap();

    // B9：`first.pos` 已被上一轮消费，但仍在续传窗口内 ⇒ 客户端重放必须成功，
    // 而不是回 `M_UNKNOWN_POS` 被迫 resetup（上游 Synapse 的
    // `SlidingSyncConnection` 用有界 token 列表保留最近若干位点，语义相同）。
    let replayed =
        service.sync(&user_id, "DEV1", make_request(Some(first.pos.clone()))).await.expect("已消费的 pos 必须可续传");
    assert_ne!(replayed.pos, second.pos, "续传也必须签发新的 pos");
}

#[tokio::test]
async fn test_update_room_state() {
    let pool = crate::require_test_pool().await;
    let _ = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@update_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    update_room_state(
        &pool,
        &user_id,
        "DEV1",
        &room_id,
        None,
        1000,
        2,
        5,
        true,
        false,
        Some("Test Room"),
        Some("mxc://avatar"),
    )
    .await
    .unwrap();

    let storage = SlidingSyncStorage::new(pool.clone());
    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();

    assert_eq!(room.bump_stamp, Some(1000));
    assert_eq!(room.highlight_count, 2);
    assert_eq!(room.notification_count, 5);
    assert!(room.is_dm);
    assert!(!room.is_encrypted);
    assert_eq!(room.name, Some("Test Room".to_string()));
}

#[tokio::test]
async fn test_bump_room() {
    let pool = crate::require_test_pool().await;
    let _ = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@bump_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 1000, 0, 0, false, false, None, None).await.unwrap();

    bump_room(&pool, &user_id, "DEV1", &room_id, None, 3000).await.unwrap();

    let storage = SlidingSyncStorage::new(pool.clone());
    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.bump_stamp, Some(3000));

    bump_room(&pool, &user_id, "DEV1", &room_id, None, 2000).await.unwrap();

    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.bump_stamp, Some(3000));
}

#[tokio::test]
async fn test_update_notification_counts() {
    let pool = crate::require_test_pool().await;
    let _ = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@notif_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 1000, 0, 0, false, false, None, None).await.unwrap();

    update_notification_counts(&pool, &user_id, "DEV1", &room_id, None, 7, 15).await.unwrap();

    let storage = SlidingSyncStorage::new(pool.clone());
    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.highlight_count, 7);
    assert_eq!(room.notification_count, 15);
}

#[tokio::test]
async fn test_remove_room() {
    let pool = crate::require_test_pool().await;
    let _ = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@remove_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 1000, 0, 0, false, false, None, None).await.unwrap();

    remove_room(&pool, &user_id, "DEV1", &room_id, None).await.unwrap();

    let storage = SlidingSyncStorage::new(pool.clone());
    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap();
    assert!(room.is_none());
}

#[tokio::test]
async fn test_cleanup_expired_tokens() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@cleanup_{suffix}:localhost");

    let storage = SlidingSyncStorage::new(pool.clone());
    let token = storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();

    let past_expiry = current_timestamp_millis() - 1000;
    sqlx::query("UPDATE sliding_sync_tokens SET expires_at = $1 WHERE id = $2")
        .bind(past_expiry)
        .bind(token.id)
        .execute(pool.as_ref())
        .await
        .unwrap();

    let deleted = service.cleanup_expired_tokens().await.unwrap();
    assert_eq!(deleted, 1);
}

#[tokio::test]
async fn test_get_room_token_sync() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@token_sync_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    let storage = SlidingSyncStorage::new(pool.clone());
    storage.create_or_update_token(&user_id, "DEV1", None, 0).await.unwrap();

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 1000, 1, 3, false, false, Some("Sync Room"), None)
        .await
        .unwrap();

    let (entries, total) = service.get_room_token_sync(&room_id, 10, None).await.unwrap();
    assert_eq!(total, 1);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, Some("Sync Room".to_string()));
}

#[tokio::test]
async fn test_sync_with_room_subscriptions() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@sub_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 1000, 0, 0, false, false, Some("Sub Room"), None)
        .await
        .unwrap();

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let request = SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions: Some(serde_json::json!({
            &room_id: {
                "timeline_limit": 10
            }
        })),
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let response = service.sync(&user_id, "DEV1", request).await.unwrap();
    let rooms = joined_rooms(&response);
    assert!(rooms.contains_key(&room_id));
}

#[tokio::test]
async fn test_sync_with_unsubscribe_rooms() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@unsub_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 1000, 0, 0, false, false, None, None).await.unwrap();

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let request = SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: Some(vec![room_id.clone()]),
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let response = service.sync(&user_id, "DEV1", request).await.unwrap();
    assert!(!response.pos.is_empty());

    let storage = SlidingSyncStorage::new(pool.clone());
    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap();
    assert!(room.is_none());
}

#[tokio::test]
async fn test_sync_with_filters() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@filter_{suffix}:localhost");

    update_room_state(
        &pool,
        &user_id,
        "DEV1",
        &format!("!dm_{suffix}:localhost"),
        None,
        100,
        0,
        0,
        true,
        false,
        Some("DM Room"),
        None,
    )
    .await
    .unwrap();
    update_room_state(
        &pool,
        &user_id,
        "DEV1",
        &format!("!group_{suffix}:localhost"),
        None,
        200,
        0,
        0,
        false,
        false,
        Some("Group Room"),
        None,
    )
    .await
    .unwrap();

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: Some(SlidingSyncFilters { is_dm: Some(true), ..Default::default() }),
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let request = SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let response = service.sync(&user_id, "DEV1", request).await.unwrap();
    let rooms = joined_rooms(&response);
    assert_eq!(
        rooms.len(),
        1,
        "is_dm=true 的过滤列表只应返回 DM 房间，实际返回：{:?}",
        rooms.keys().collect::<Vec<_>>()
    );
    assert!(rooms.contains_key(&format!("!dm_{suffix}:localhost")));
}

#[tokio::test]
async fn test_sync_multiple_lists() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@multi_{suffix}:localhost");

    update_room_state(
        &pool,
        &user_id,
        "DEV1",
        &format!("!room1_{suffix}:localhost"),
        None,
        100,
        0,
        0,
        false,
        false,
        None,
        None,
    )
    .await
    .unwrap();

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 10]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );
    lists.insert(
        "invites".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 10]],
            sort: vec!["by_recency".to_string()],
            filters: Some(SlidingSyncFilters { is_invite: Some(true), ..Default::default() }),
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let request = SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let response = service.sync(&user_id, "DEV1", request).await.unwrap();
    let lists_obj = response.lists.as_object().unwrap();
    assert!(lists_obj.contains_key("main"));
    assert!(lists_obj.contains_key("invites"));
}

#[tokio::test]
async fn test_sync_with_empty_lists() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@empty_{suffix}:localhost");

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

    let response = service.sync(&user_id, "DEV1", request).await.unwrap();
    assert!(!response.pos.is_empty());
}

#[tokio::test]
async fn test_update_room_state_with_conn_id_isolation() {
    let pool = crate::require_test_pool().await;
    let _ = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@conn_iso_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 1000, 1, 2, false, false, Some("No Conn"), None)
        .await
        .unwrap();
    update_room_state(
        &pool,
        &user_id,
        "DEV1",
        &room_id,
        Some("conn1"),
        1000,
        3,
        4,
        false,
        false,
        Some("With Conn"),
        None,
    )
    .await
    .unwrap();

    let storage = SlidingSyncStorage::new(pool.clone());
    let room_none = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();
    let room_conn = storage.get_room(&user_id, "DEV1", &room_id, Some("conn1")).await.unwrap().unwrap();

    assert_ne!(room_none.id, room_conn.id);
    assert_eq!(room_none.name, Some("No Conn".to_string()));
    assert_eq!(room_conn.name, Some("With Conn".to_string()));
}

#[tokio::test]
async fn test_remove_room_different_conn_id_no_cross_delete() {
    let pool = crate::require_test_pool().await;
    let _ = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@cross_del_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 1000, 0, 0, false, false, None, None).await.unwrap();
    update_room_state(&pool, &user_id, "DEV1", &room_id, Some("conn1"), 1000, 0, 0, false, false, None, None)
        .await
        .unwrap();

    remove_room(&pool, &user_id, "DEV1", &room_id, None).await.unwrap();

    let storage = SlidingSyncStorage::new(pool.clone());
    let room_none = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap();
    assert!(room_none.is_none());

    let room_conn = storage.get_room(&user_id, "DEV1", &room_id, Some("conn1")).await.unwrap();
    assert!(room_conn.is_some());
}

#[tokio::test]
async fn test_sync_pos_advances_on_each_request() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@advance_{suffix}:localhost");

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let mut positions = Vec::new();
    for _ in 0..3 {
        let request = SlidingSyncRequest {
            conn_id: None,
            lists: lists.clone(),
            room_subscriptions: None,
            unsubscribe_rooms: None,
            extensions: None,
            pos: positions.last().cloned(),
            timeout: None,
            client_timeout: None,
            txn_id: None,
        };

        let response = service.sync(&user_id, "DEV1", request).await.unwrap();
        positions.push(response.pos);
    }

    let pos_values: Vec<i64> = positions.iter().map(|p| p.parse::<i64>().unwrap()).collect();
    assert!(pos_values.windows(2).all(|w| w[1] > w[0]));
}

#[tokio::test]
async fn test_sync_with_account_data_extension() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@ext_ad_{suffix}:localhost");

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let request = SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: Some(serde_json::json!({
            "account_data": true
        })),
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let response = service.sync(&user_id, "DEV1", request).await.unwrap();
    assert!(response.extensions.is_some());
    let ext = response.extensions.unwrap();
    assert!(ext.get("account_data").is_some());
}

#[tokio::test]
async fn test_sync_without_extensions_returns_none() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@no_ext_{suffix}:localhost");

    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );

    let request = SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    };

    let response = service.sync(&user_id, "DEV1", request).await.unwrap();
    assert!(response.extensions.is_none());
}

#[tokio::test]
async fn test_update_room_state_preserves_higher_bump_stamp() {
    let pool = crate::require_test_pool().await;
    let _ = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@bump_preserve_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 5000, 0, 0, false, false, None, None).await.unwrap();

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 3000, 1, 1, false, false, None, None).await.unwrap();

    let storage = SlidingSyncStorage::new(pool.clone());
    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.bump_stamp, Some(5000));
}

#[tokio::test]
async fn test_update_room_state_preserves_name_when_null() {
    let pool = crate::require_test_pool().await;
    let _ = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@name_preserve_{suffix}:localhost");
    let room_id = format!("!room_{suffix}:localhost");

    update_room_state(
        &pool,
        &user_id,
        "DEV1",
        &room_id,
        None,
        1000,
        0,
        0,
        false,
        false,
        Some("Original Name"),
        Some("mxc://orig"),
    )
    .await
    .unwrap();

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 2000, 1, 1, false, false, None, None).await.unwrap();

    let storage = SlidingSyncStorage::new(pool.clone());
    let room = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.name, Some("Original Name".to_string()));
    assert_eq!(room.avatar, Some("mxc://orig".to_string()));
}

// =============================================================================
// P1-5: Sliding Sync 订阅变更即时响应 (Synapse #19714 / #19734)
//
// 上游修复：在 long-poll 模式下，当客户端在等待期间发送了订阅变更请求
// (room_subscriptions / unsubscribe_rooms / required_state / timeline_limit)，
// 服务器应立即返回新响应，而不是继续等待 long-poll 超时。
//
// synapse-rust 当前是同步轮询模式（无 long-poll），订阅变更天然在新请求中
// 立即生效。以下测试验证此行为，作为回归保护：如果未来引入 long-poll 模式，
// 这些测试确保订阅变更仍然立即响应。
// =============================================================================

/// 辅助函数：构造一个空的 main list 请求。
fn make_p1_5_request(
    lists: HashMap<String, SlidingSyncListData>,
    room_subscriptions: Option<serde_json::Value>,
    unsubscribe_rooms: Option<Vec<String>>,
    pos: Option<String>,
) -> SlidingSyncRequest {
    SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions,
        unsubscribe_rooms,
        extensions: None,
        pos,
        timeout: None,
        client_timeout: None,
        txn_id: None,
    }
}

/// 辅助函数：构造 main list（范围 [0, 20]）。
fn make_p1_5_main_list() -> HashMap<String, SlidingSyncListData> {
    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );
    lists
}

/// P1-5 场景 1: room_subscriptions 变更即时响应。
///
/// 步骤：
/// 1. 创建 room_A 和 room_B 两个房间
/// 2. 第一次 sync：订阅 room_A，验证响应包含 room_A 不包含 room_B
/// 3. 第二次 sync：订阅 room_B（不再订阅 room_A），验证响应包含 room_B 不包含 room_A
///
/// 期望：第二次响应立即反映订阅变更，无需等待。
#[tokio::test]
async fn test_p1_5_room_subscription_change_reflected_immediately() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@p15_sub_{suffix}:localhost");
    let room_a = format!("!roomA_{suffix}:localhost");
    crate::ensure_test_room(&pool, &room_a).await;
    let room_b = format!("!roomB_{suffix}:localhost");
    crate::ensure_test_room(&pool, &room_b).await;

    // 物化两个房间
    update_room_state(&pool, &user_id, "DEV1", &room_a, None, 1000, 0, 0, false, false, Some("Room A"), None)
        .await
        .unwrap();
    update_room_state(&pool, &user_id, "DEV1", &room_b, None, 2000, 0, 0, false, false, Some("Room B"), None)
        .await
        .unwrap();

    // 第一次 sync：订阅 room_A
    let request1 = make_p1_5_request(
        make_p1_5_main_list(),
        Some(serde_json::json!({
            &room_a: { "timeline_limit": 10 }
        })),
        None,
        None,
    );
    let response1 = service.sync(&user_id, "DEV1", request1).await.unwrap();
    let rooms1 = joined_rooms(&response1);
    assert!(rooms1.contains_key(&room_a), "first sync should include room_A in response (subscribed)");

    // 第二次 sync：订阅 room_B（不再订阅 room_A）
    let request2 = make_p1_5_request(
        make_p1_5_main_list(),
        Some(serde_json::json!({
            &room_b: { "timeline_limit": 10 }
        })),
        None,
        Some(response1.pos.clone()),
    );
    let response2 = service.sync(&user_id, "DEV1", request2).await.unwrap();
    let rooms2 = joined_rooms(&response2);
    assert!(rooms2.contains_key(&room_b), "second sync should immediately include room_B (new subscription)");
    // room_A 仍然可能在响应中（因为它在 main list 范围内），但 room_B 必须立即出现
    // 关键点：room_B 的订阅变更在第二次请求中立即生效，无需等待
}

/// P1-5 场景 2: unsubscribe_rooms 即时生效。
///
/// 步骤：
/// 1. 创建并订阅 room_A
/// 2. 第二次 sync：unsubscribe_rooms: [room_A]
/// 3. 验证 room_A 已从存储中删除
///
/// 期望：unsubscribe 在当次请求中立即生效。
#[tokio::test]
async fn test_p1_5_unsubscribe_rooms_takes_effect_immediately() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@p15_unsub_{suffix}:localhost");
    let room_a = format!("!roomA_{suffix}:localhost");
    crate::ensure_test_room(&pool, &room_a).await;

    update_room_state(&pool, &user_id, "DEV1", &room_a, None, 1000, 0, 0, false, false, Some("Room A"), None)
        .await
        .unwrap();

    // 第一次 sync：订阅 room_A
    let request1 = make_p1_5_request(
        make_p1_5_main_list(),
        Some(serde_json::json!({
            &room_a: { "timeline_limit": 10 }
        })),
        None,
        None,
    );
    let response1 = service.sync(&user_id, "DEV1", request1).await.unwrap();
    let rooms1 = joined_rooms(&response1);
    assert!(rooms1.contains_key(&room_a), "first sync should include room_A");

    // 第二次 sync：unsubscribe room_A
    let request2 =
        make_p1_5_request(make_p1_5_main_list(), None, Some(vec![room_a.clone()]), Some(response1.pos.clone()));
    let response2 = service.sync(&user_id, "DEV1", request2).await.unwrap();
    assert!(!response2.pos.is_empty(), "second sync should succeed");

    // 验证 room_A 已从存储中删除（unsubscribe 立即生效）
    let storage = SlidingSyncStorage::new(pool.clone());
    let room = storage.get_room(&user_id, "DEV1", &room_a, None).await.unwrap();
    assert!(room.is_none(), "room_A should be deleted from storage after unsubscribe");
}

/// P1-5 场景 3: required_state 变更即时响应。
///
/// 步骤：
/// 1. 创建 room_A，写入 m.room.name 状态事件
/// 2. 第一次 sync：订阅 room_A，required_state = []（空）
/// 3. 第二次 sync：订阅 room_A，required_state = [["m.room.name", ""]]
/// 4. 验证第二次响应的 required_state 立即包含 m.room.name 事件
///
/// 期望：required_state 变更在第二次请求中立即生效。
#[tokio::test]
async fn test_p1_5_required_state_change_reflected_immediately() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@p15_rs_{suffix}:localhost");
    let room_a = format!("!roomA_{suffix}:localhost");
    crate::ensure_test_room(&pool, &room_a).await;

    update_room_state(&pool, &user_id, "DEV1", &room_a, None, 1000, 0, 0, false, false, Some("Room A"), None)
        .await
        .unwrap();

    // 写入 m.room.name 状态事件到 events 表（供 required_state 查询）
    let name_event_id = format!("$name_{suffix}:localhost");
    sqlx::query(
        r#"
        INSERT INTO events (event_id, room_id, user_id, sender, event_type, content, state_key, depth, origin_server_ts, processed_at, not_before, is_redacted, status, origin)
        VALUES ($1, $2, $3, $3, 'm.room.name', '{"name": "Room A"}', '', 1, 1000, 1000, 0, FALSE, 'processed', 'localhost')
        "#,
    )
    .bind(&name_event_id)
    .bind(&room_a)
    .bind(&user_id)
    .execute(pool.as_ref())
    .await
    .unwrap();

    // 直插 events 绕过了写路径的当前状态播种，补记录后 required_state 才可读。
    let group_id = seed_state_group(&pool, &room_a, &name_event_id, suffix).await;
    StateGroupStorage::new(&pool)
        .set_state_entry(group_id, "m.room.name", "", &name_event_id)
        .await
        .expect("set_state_entry");

    // 第一次 sync：订阅 room_A，required_state = []（空，不返回任何状态）
    let request1 = make_p1_5_request(
        make_p1_5_main_list(),
        Some(serde_json::json!({
            &room_a: {
                "timeline_limit": 0,
                "required_state": []
            }
        })),
        None,
        None,
    );
    let response1 = service.sync(&user_id, "DEV1", request1).await.unwrap();
    let rooms1 = joined_rooms(&response1);
    let room_a_resp1 = rooms1.get(&room_a).expect("room_A should be in response");
    let required_state1 = room_a_resp1.get("required_state").and_then(|v| v.as_array());
    assert!(
        required_state1.is_none_or(|arr| arr.is_empty()),
        "first sync with empty required_state should return no state events, got: {:?}",
        required_state1
    );

    // 第二次 sync：订阅 room_A，required_state = [["m.room.name", ""]]
    let request2 = make_p1_5_request(
        make_p1_5_main_list(),
        Some(serde_json::json!({
            &room_a: {
                "timeline_limit": 0,
                "required_state": [["m.room.name", ""]]
            }
        })),
        None,
        Some(response1.pos.clone()),
    );
    let response2 = service.sync(&user_id, "DEV1", request2).await.unwrap();
    let rooms2 = joined_rooms(&response2);
    let room_a_resp2 = rooms2.get(&room_a).expect("room_A should be in second response");
    let required_state2 = room_a_resp2
        .get("required_state")
        .and_then(|v| v.as_array())
        .expect("required_state should be an array in second response");
    assert!(
        !required_state2.is_empty(),
        "second sync with required_state=[[m.room.name,\"\"]] should immediately return name event, got: {:?}",
        required_state2
    );
    // 验证返回的事件类型是 m.room.name
    let event_type = required_state2[0].get("type").and_then(|v| v.as_str());
    assert_eq!(event_type, Some("m.room.name"), "required_state event should be m.room.name, got: {:?}", event_type);
}

/// P1-5 场景 4: timeline_limit 变更即时响应。
///
/// 步骤：
/// 1. 创建 room_A，写入 2 条 timeline 事件
/// 2. 第一次 sync：timeline_limit = 1
/// 3. 第二次 sync：timeline_limit = 10
/// 4. 验证第二次响应的 timeline 立即包含更多事件
///
/// 期望：timeline_limit 变更在第二次请求中立即生效。
#[tokio::test]
async fn test_p1_5_timeline_limit_change_reflected_immediately() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@p15_tl_{suffix}:localhost");
    let room_a = format!("!roomA_{suffix}:localhost");
    crate::ensure_test_room(&pool, &room_a).await;

    update_room_state(&pool, &user_id, "DEV1", &room_a, None, 1000, 0, 0, false, false, Some("Room A"), None)
        .await
        .unwrap();

    // 写入 2 条 timeline 事件
    for i in 0..2 {
        sqlx::query(
            r#"
            INSERT INTO events (event_id, room_id, user_id, sender, event_type, content, state_key, depth, origin_server_ts, processed_at, not_before, is_redacted, status, origin)
            VALUES ($1, $2, $3, $3, 'm.room.message', $4, NULL, $5, $6, $6, 0, FALSE, 'processed', 'localhost')
            "#,
        )
        .bind(format!("$msg{i}_{suffix}:localhost"))
        .bind(&room_a)
        .bind(&user_id)
        .bind(serde_json::json!({"body": format!("msg {i}"), "msgtype": "m.text"}))
        .bind(i + 1)
        .bind(2000 + i)
        .execute(pool.as_ref())
        .await
        .unwrap();
    }

    // 直插 events 绕过了写路径的当前状态播种；该用例 required_state 为空，
    // 但状态读取本身仍是 fail-closed，所以要补一条（无状态条目的）记录。
    seed_state_group(&pool, &room_a, &format!("$msg0_{suffix}:localhost"), suffix).await;

    // 第一次 sync：timeline_limit = 1
    let request1 = make_p1_5_request(
        make_p1_5_main_list(),
        Some(serde_json::json!({
            &room_a: {
                "timeline_limit": 1,
                "required_state": []
            }
        })),
        None,
        None,
    );
    let response1 = service.sync(&user_id, "DEV1", request1).await.unwrap();
    let rooms1 = joined_rooms(&response1);
    let room_a_resp1 = rooms1.get(&room_a).expect("room_A should be in first response");
    let timeline1 =
        room_a_resp1.get("timeline").and_then(|v| v.as_array()).expect("timeline should be an array in first response");
    assert_eq!(
        timeline1.len(),
        1,
        "first sync with timeline_limit=1 should return exactly 1 event, got: {}",
        timeline1.len()
    );

    // 第二次 sync：timeline_limit = 10
    let request2 = make_p1_5_request(
        make_p1_5_main_list(),
        Some(serde_json::json!({
            &room_a: {
                "timeline_limit": 10,
                "required_state": []
            }
        })),
        None,
        Some(response1.pos.clone()),
    );
    let response2 = service.sync(&user_id, "DEV1", request2).await.unwrap();
    let rooms2 = joined_rooms(&response2);
    let room_a_resp2 = rooms2.get(&room_a).expect("room_A should be in second response");
    let timeline2 = room_a_resp2
        .get("timeline")
        .and_then(|v| v.as_array())
        .expect("timeline should be an array in second response");
    assert!(
        timeline2.len() >= 2,
        "second sync with timeline_limit=10 should immediately return at least 2 events, got: {}",
        timeline2.len()
    );
}

// =============================================================================
// P1-6: /sync 瞬态错误缓存修复验证 (Synapse #19845)
//
// 上游修复：`/sync` 不应缓存瞬态错误响应（如数据库短暂故障）。
// synapse-rust 的 `/sync` (v3) 没有 response cache，不存在此问题。
// MSC4186 sliding sync 的 txn_id 缓存已明确：只在 `Ok` 时缓存。
// 此测试验证 txn_id 缓存行为：成功响应被缓存，失败响应不被缓存。
// =============================================================================

/// P1-6 场景 1: 成功响应应被 txn_id 缓存（基线行为）。
#[tokio::test]
async fn test_p1_6_successful_response_is_cached_under_txn_id() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@p16_ok_{suffix}:localhost");
    let txn_id = format!("txn-p16-ok-{suffix}");

    let request = SlidingSyncRequest {
        conn_id: None,
        lists: make_p1_5_main_list(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: Some(txn_id.clone()),
    };

    // 第一次请求 — 应成功并被缓存
    let response1 = service.sync(&user_id, "DEV1", request).await.expect("first sync should succeed");
    assert!(!response1.pos.is_empty());

    // 第二次请求使用相同 txn_id — 应命中缓存返回相同 pos
    let request2 = SlidingSyncRequest {
        conn_id: None,
        lists: make_p1_5_main_list(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: Some(txn_id.clone()),
    };
    let response2 = service.sync(&user_id, "DEV1", request2).await.expect("cached sync should succeed");
    assert_eq!(
        response1.pos, response2.pos,
        "P1-6 baseline: successful response with same txn_id should be cached and return same pos"
    );
}

/// P1-6 场景 2: 失败响应不应被 txn_id 缓存。
///
/// 验证方式：发送一个会失败的请求（使用无效 pos），确认错误不被缓存。
/// 如果错误被缓存，后续相同 txn_id 的请求会持续返回错误。
#[tokio::test]
async fn test_p1_6_failed_response_not_cached_under_txn_id() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@p16_err_{suffix}:localhost");
    let txn_id = format!("txn-p16-err-{suffix}");

    // 使用无效 pos 触发失败
    let request_with_invalid_pos = SlidingSyncRequest {
        conn_id: None,
        lists: make_p1_5_main_list(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: Some("invalid-pos-token-p1-6".to_string()),
        timeout: None,
        client_timeout: None,
        txn_id: Some(txn_id.clone()),
    };

    // 第一次请求 — 应失败（无效 pos）
    let result1 = service.sync(&user_id, "DEV1", request_with_invalid_pos).await;
    assert!(result1.is_err(), "sync with invalid pos should fail");

    // 第二次请求使用相同 txn_id 但有效参数 — 应成功（不命中缓存的错误）
    let request_valid = SlidingSyncRequest {
        conn_id: None,
        lists: make_p1_5_main_list(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos: None,
        timeout: None,
        client_timeout: None,
        txn_id: Some(txn_id.clone()),
    };
    let response2 = service.sync(&user_id, "DEV1", request_valid).await;
    assert!(
        response2.is_ok(),
        "P1-6: failed response must NOT be cached — second request with same txn_id but valid params should succeed, got error: {:?}",
        response2.err()
    );
}

// ── S14/SS-10: 增量 timeline 水位线回写 ────────────────────────────────────
//
// 验收路径（对应优化方案 S14）：
//   1. 初始同步把「读阶段开始时的最大 stream_ordering」快照写入 token 行；
//   2. 客户端离线期间到达的新事件，增量同步只下发水位线之后的事件
//      （不得重复下发已收事件，也不得丢弃）；
//   3. 增量同步结束时把新的最大流水号回写 token 行，作为下一轮水位线；
//   4. 无新事件时再次增量同步不重复下发。

async fn insert_wm_message_event(pool: &Arc<sqlx::PgPool>, event_id: &str, room_id: &str, user_id: &str, ts: i64) {
    // `events` references `rooms`, and this helper is the only writer for the S14 test.
    crate::ensure_test_room(pool, room_id).await;
    sqlx::query(
        r#"
        INSERT INTO events (event_id, room_id, user_id, sender, event_type, content, state_key, depth, origin_server_ts, processed_at, not_before, is_redacted, status, origin)
        VALUES ($1, $2, $3, $3, 'm.room.message', '{"msgtype":"m.text","body":"wm"}', NULL, 1, $4, $4, 0, FALSE, 'processed', 'localhost')
        "#,
    )
    .bind(event_id)
    .bind(room_id)
    .bind(user_id)
    .bind(ts)
    .execute(pool.as_ref())
    .await
    .expect("insert watermark test event");
}

async fn wm_max_stream_ordering(pool: &Arc<sqlx::PgPool>) -> i64 {
    sqlx::query_scalar("SELECT COALESCE(MAX(stream_ordering), 0) FROM events")
        .fetch_one(pool.as_ref())
        .await
        .expect("max stream_ordering")
}

fn make_wm_request(room_id: &str, pos: Option<String>) -> SlidingSyncRequest {
    SlidingSyncRequest {
        conn_id: None,
        lists: HashMap::new(),
        room_subscriptions: Some(serde_json::json!({ room_id: { "timeline_limit": 10 } })),
        unsubscribe_rooms: None,
        extensions: None,
        pos,
        // timeout=0：空闲长轮询立即返回，避免测试在 park 上空等
        timeout: Some(0),
        client_timeout: None,
        txn_id: None,
    }
}

fn wm_timeline_event_ids(response: &synapse_storage::sliding_sync::SlidingSyncResponse, room_id: &str) -> Vec<String> {
    joined_rooms(response)
        .get(room_id)
        .and_then(|room| room.get("timeline"))
        .and_then(|timeline| timeline.as_array())
        .map(|events| {
            events.iter().filter_map(|e| e.get("event_id").and_then(|id| id.as_str()).map(str::to_string)).collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn test_s14_watermark_writeback_across_incremental_syncs() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@wm_{suffix}:localhost");
    let room_id = format!("!wm_{suffix}:localhost");

    update_room_state(&pool, &user_id, "DEV1", &room_id, None, 1000, 0, 0, false, false, Some("WM Room"), None)
        .await
        .unwrap();

    // E1：初始同步前已存在的事件
    let e1 = format!("$wm_e1_{suffix}:localhost");
    insert_wm_message_event(&pool, &e1, &room_id, &user_id, 1000).await;
    let snapshot1 = wm_max_stream_ordering(&pool).await;

    // 1) 初始同步：timeline 含 E1，token 行写入读快照
    let resp1 = service.sync(&user_id, "DEV1", make_wm_request(&room_id, None)).await.unwrap();
    assert!(wm_timeline_event_ids(&resp1, &room_id).contains(&e1), "初始同步应下发已存在事件 E1");

    let storage = SlidingSyncStorage::new(pool.clone());
    let token1 = storage.get_token(&user_id, "DEV1", None).await.unwrap().expect("token row should exist");
    assert_eq!(token1.event_stream_pos, snapshot1, "初始同步应把读阶段快照写入 token 行作为水位线");

    // E2：客户端两次请求之间（“离线期间”）到达的新事件
    let e2 = format!("$wm_e2_{suffix}:localhost");
    insert_wm_message_event(&pool, &e2, &room_id, &user_id, 2000).await;
    let snapshot2 = wm_max_stream_ordering(&pool).await;
    assert!(snapshot2 > snapshot1, "E2 的 stream_ordering 应推进最大流水号");

    // 2) 增量同步：timeline 只含 E2，不重复下发 E1
    let resp2 = service.sync(&user_id, "DEV1", make_wm_request(&room_id, Some(resp1.pos.clone()))).await.unwrap();
    let timeline2 = wm_timeline_event_ids(&resp2, &room_id);
    assert!(timeline2.contains(&e2), "增量同步必须下发水位线之后的新事件 E2，got: {:?}", timeline2);
    assert!(!timeline2.contains(&e1), "增量同步不得重复下发已收事件 E1，got: {:?}", timeline2);

    // 3) 水位线回写：token 行更新为新快照，pos 同步前进
    let token2 = storage.get_token(&user_id, "DEV1", None).await.unwrap().expect("token row should exist");
    assert_eq!(token2.event_stream_pos, snapshot2, "增量同步结束应把新快照回写为下一轮水位线");
    assert!(token2.pos > token1.pos, "pos 应随每轮同步前进");

    // 4) 无新事件再次增量：不重复下发 E2
    let resp3 = service.sync(&user_id, "DEV1", make_wm_request(&room_id, Some(resp2.pos.clone()))).await.unwrap();
    let timeline3 = wm_timeline_event_ids(&resp3, &room_id);
    assert!(timeline3.is_empty(), "无新事件时增量 timeline 必须为空（不重复下发 E2），got: {:?}", timeline3);
}

// ── S7: presence 去重状态跨实例存活（L1 丢失后回源 Redis）──────────────────
//
// 回归场景：两个「实例」（各自独立 L1、共享同一 Redis）。实例 A 完成初始同步
// 写入 presence 去重状态后，客户端被路由到实例 B 做增量同步。修复前 B 的
// 同步 get_raw 只读 L1 → 误判 changed=true → presence 回声 → extensions
// 非空 → is_idle 失效 → 忙循环复发。修复后 B 回源 Redis，去重仍然生效。
#[tokio::test]
async fn test_s7_presence_dedup_survives_local_cache_loss() {
    use deadpool_redis::{Config as RedisPoolConfig, Runtime};

    let pool = crate::require_test_pool().await;

    let redis_pool =
        RedisPoolConfig::from_url("redis://127.0.0.1:6379").create_pool(Some(Runtime::Tokio1)).expect("redis pool");
    match tokio::time::timeout(std::time::Duration::from_millis(800), redis_pool.get()).await {
        Ok(Ok(conn)) => drop(conn),
        _ => {
            eprintln!("skip: local redis unavailable");
            return;
        }
    }

    let make_cache = || Arc::new(CacheManager::with_redis_pool(redis_pool.clone(), &CacheConfig::default()));
    let service_a = create_service_with_cache(&pool, make_cache());
    let service_b = create_service_with_cache(&pool, make_cache());

    let suffix = unique_id();
    let user_id = format!("@s7_{suffix}:localhost");
    let conn_id = format!("s7conn_{suffix}");

    let make_req = |pos: Option<String>| SlidingSyncRequest {
        conn_id: Some(conn_id.clone()),
        lists: HashMap::new(),
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: Some(serde_json::json!({ "presence": { "enabled": true } })),
        pos,
        timeout: Some(0),
        client_timeout: None,
        txn_id: None,
    };

    // 初始同步（实例 A）：presence 负载随响应下发，去重状态写 L1_A + Redis
    let resp1 = service_a.sync(&user_id, "DEV1", make_req(None)).await.unwrap();
    let ext1 = resp1.extensions.as_ref().expect("initial sync should carry extensions");
    assert!(ext1["presence"].get("events").is_some(), "初始同步必须包含 presence 事件负载");

    // 同实例增量（基线）：payload 未变 → 不再携带 events
    let resp2 = service_a.sync(&user_id, "DEV1", make_req(Some(resp1.pos.clone()))).await.unwrap();
    let ext2 = resp2.extensions.as_ref().expect("extensions should be present");
    assert!(ext2["presence"].get("events").is_none(), "同实例增量不应回声 presence，got: {:?}", ext2["presence"]);

    // 跨实例增量（B 的 L1 无该键）：修复前回声，修复后回源 Redis 无回声
    let resp3 = service_b.sync(&user_id, "DEV1", make_req(Some(resp2.pos.clone()))).await.unwrap();
    let ext3 = resp3.extensions.as_ref().expect("extensions should be present");
    assert!(
        ext3["presence"].get("events").is_none(),
        "跨实例后 presence 去重必须仍然生效（S7 复发开关），got: {:?}",
        ext3["presence"]
    );
}

// ── B6：每轮 sync 按 membership 对账物化房间集合 ─────────────────────────────
//
// 回归场景（TJG 前后端联调报告 §7.3.1 B6，唯一 P0）：客户端持久化 `pos` 后再次
// 增量同步。修复前物化只在 `pos == null` 的初始同步里执行，且只认 `join`：
//   * 上次同步之后新加入的房间永远不会出现在列表里（只能删掉 App 重来）；
//   * 被邀请的房间从来不会被物化（`is_invited` 恒 false）。
// 上游 Synapse 在 `handlers/sliding_sync/room_lists.py` 里每轮都按 token 重算
// membership 与已发送房间的差集，这里对齐同一语义。

async fn seed_membership(pool: &Arc<sqlx::PgPool>, user_id: &str, room_id: &str, membership: &str) {
    crate::ensure_test_user(pool, user_id).await;
    crate::ensure_test_room(pool, room_id).await;
    sqlx::query(
        r#"
        INSERT INTO room_memberships (room_id, user_id, membership)
        VALUES ($1, $2, $3)
        ON CONFLICT (room_id, user_id) DO UPDATE SET membership = EXCLUDED.membership
        "#,
    )
    .bind(room_id)
    .bind(user_id)
    .bind(membership)
    .execute(pool.as_ref())
    .await
    .expect("seed room membership");
}

fn make_list_request(pos: Option<String>) -> SlidingSyncRequest {
    let mut lists = HashMap::new();
    lists.insert(
        "main".to_string(),
        SlidingSyncListData {
            ranges: vec![vec![0, 20]],
            sort: vec!["by_recency".to_string()],
            filters: None,
            timeline_limit: None,
            required_state: None,
            slow_by: None,
            bump_event_types: None,
        },
    );
    SlidingSyncRequest {
        conn_id: None,
        lists,
        room_subscriptions: None,
        unsubscribe_rooms: None,
        extensions: None,
        pos,
        // timeout=0：空闲长轮询立即返回，测试不 park
        timeout: Some(0),
        client_timeout: None,
        txn_id: None,
    }
}

#[tokio::test]
async fn test_b6_incremental_sync_materialises_newly_joined_room() {
    let pool = crate::require_test_pool().await;
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let service = create_service_with_cache(&pool, cache.clone());
    let suffix = unique_id();
    let user_id = format!("@b6_incr_{suffix}:localhost");
    let room_a = format!("!b6_incr_a_{suffix}:localhost");
    let room_b = format!("!b6_incr_b_{suffix}:localhost");

    seed_membership(&pool, &user_id, &room_a, "join").await;
    let resp1 = service.sync(&user_id, "DEV1", make_list_request(None)).await.unwrap();
    assert!(joined_rooms(&resp1).contains_key(&room_a), "初始同步应包含已加入房间 A");

    // BUS-05 把 reconcile 节流为 5s/连接；清掉标记等价于窗口过期，避免用真实
    // sleep 等固定窗口（TEST-05：不新增时序等待）。
    cache.delete(&format!("sliding_sync:reconcile:{user_id}:DEV1:-")).await;

    // 客户端两次同步之间加入新房间 B（并落一条消息，确保响应不是空闲分支）
    seed_membership(&pool, &user_id, &room_b, "join").await;
    insert_wm_message_event(
        &pool,
        &format!("$b6_incr_{suffix}:localhost"),
        &room_b,
        &user_id,
        current_timestamp_millis(),
    )
    .await;

    let resp2 = service.sync(&user_id, "DEV1", make_list_request(Some(resp1.pos.clone()))).await.unwrap();
    let rooms2 = joined_rooms(&resp2);
    let room_b_json = rooms2.get(&room_b).unwrap_or_else(|| panic!("增量同步必须把新加入的房间 B 物化进列表"));
    // P3-2：`initial` 不能再只看 `pos.is_none()`。B 是连接里第一次出现的房间，
    // 即使本次是增量同步也必须 `initial: true`，否则客户端拿到的 timeline 被
    // 水位线裁过、状态却不完整。
    assert_eq!(
        room_b_json.get("initial").and_then(|value| value.as_bool()),
        Some(true),
        "pos 之后新加入的房间必须 initial=true（P3-2），got: {room_b_json:?}"
    );
    if let Some(room_a_json) = rooms2.get(&room_a) {
        assert_eq!(
            room_a_json.get("initial").and_then(|value| value.as_bool()),
            Some(false),
            "已出现过的房间在增量同步里不应再标 initial（P3-2），got: {room_a_json:?}"
        );
    }
}

#[tokio::test]
async fn test_b6_initial_sync_materialises_invited_room() {
    let pool = crate::require_test_pool().await;
    let service = create_service(&pool);
    let suffix = unique_id();
    let user_id = format!("@b6_invite_{suffix}:localhost");
    let room_id = format!("!b6_invite_{suffix}:localhost");

    seed_membership(&pool, &user_id, &room_id, "invite").await;

    let resp = service.sync(&user_id, "DEV1", make_list_request(None)).await.unwrap();
    let room = joined_rooms(&resp)
        .get(&room_id)
        .unwrap_or_else(|| panic!("被邀请的房间必须出现在滑窗列表里（B6：旧谓词只认 join）"));
    assert_eq!(
        room.get("invited").and_then(|value| value.as_bool()),
        Some(true),
        "邀请房间的 invited 必须为 true，got: {room:?}"
    );
}

#[tokio::test]
async fn test_b6_incremental_sync_removes_left_room() {
    let pool = crate::require_test_pool().await;
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let service = create_service_with_cache(&pool, cache.clone());
    let suffix = unique_id();
    let user_id = format!("@b6_leave_{suffix}:localhost");
    let room_id = format!("!b6_leave_{suffix}:localhost");

    seed_membership(&pool, &user_id, &room_id, "join").await;
    let resp1 = service.sync(&user_id, "DEV1", make_list_request(None)).await.unwrap();
    assert!(joined_rooms(&resp1).contains_key(&room_id), "初始同步应包含已加入房间");

    // BUS-05 把 reconcile 节流为 5s/连接；清掉标记等价于窗口过期，避免用真实
    // sleep 等固定窗口（TEST-05：不新增时序等待）。
    cache.delete(&format!("sliding_sync:reconcile:{user_id}:DEV1:-")).await;

    // 离开房间后，增量同步必须把物化行清掉，否则列表会永久残留已退出的会话
    seed_membership(&pool, &user_id, &room_id, "leave").await;
    let resp2 = service.sync(&user_id, "DEV1", make_list_request(Some(resp1.pos.clone()))).await.unwrap();
    assert!(!joined_rooms(&resp2).contains_key(&room_id), "离开房间后增量同步必须把它从列表移除（B6）");

    let storage = SlidingSyncStorage::new(pool.clone());
    let materialised = storage.get_room(&user_id, "DEV1", &room_id, None).await.unwrap();
    assert!(materialised.is_none(), "离开房间后物化行应被删除，got: {materialised:?}");
}

// ── P2-5：MSC4508 通用扩展格式的 `sticky_events` 扩展 ────────────────────────

#[tokio::test]
async fn test_p2_5_sticky_events_extension_is_scoped_deduplicated_and_incremental() {
    let pool = crate::require_test_pool().await;
    let service = create_service_with_sticky(&pool);
    let suffix = unique_id();
    let user_id = format!("@p25_sticky_{suffix}:localhost");
    let room_id = format!("!p25_sticky_{suffix}:localhost");
    let other_room = format!("!p25_other_{suffix}:localhost");

    seed_membership(&pool, &user_id, &room_id, "join").await;
    // `other_room` 用户没有成员关系：它的置顶属于"不可见房间"，扩展不得泄漏。
    crate::ensure_test_room(&pool, &other_room).await;

    let sticky = StickyEventStorage::new(pool.clone());
    sticky.set_is_sticky_event(&room_id, &user_id, "$p25_pin:localhost", "m.room.message", true, None).await.unwrap();
    sticky
        .set_is_sticky_event(&other_room, &user_id, "$p25_leak:localhost", "m.room.message", true, None)
        .await
        .unwrap();

    let mut request = make_list_request(None);
    request.extensions = Some(serde_json::json!({ "sticky_events": { "enabled": true } }));

    let resp1 = service.sync(&user_id, "DEV1", request).await.unwrap();
    let sticky1 = resp1
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.get("sticky_events"))
        .unwrap_or_else(|| panic!("初始同步必须下发 sticky_events，got: {:?}", resp1.extensions));
    let pos1 =
        sticky1.get("pos").and_then(|value| value.as_str()).expect("sticky_events.pos 必须是字符串游标").to_string();
    let rooms1 = sticky1.get("rooms").and_then(|value| value.as_object()).expect("rooms 必须是对象");
    assert!(rooms1.contains_key(&room_id), "已加入房间的置顶必须下发，got: {rooms1:?}");
    assert!(!rooms1.contains_key(&other_room), "不可见房间的置顶不得下发（作用域过滤），got: {rooms1:?}");
    let entries1 = rooms1[&room_id].as_array().expect("每个房间的置顶是数组");
    assert_eq!(entries1.len(), 1, "初始同步只回当前生效的置顶，got: {entries1:?}");
    assert_eq!(entries1[0]["event_id"], "$p25_pin:localhost");

    // 同一 pos 再同步：没有新 revision，扩展必须省略而不是重复整份。
    // 先落一条普通消息，确保本次走的是"有新数据"分支（否则空闲分支本来就不带扩展）。
    insert_wm_message_event(
        &pool,
        &format!("$p25_msg_{suffix}:localhost"),
        &room_id,
        &user_id,
        current_timestamp_millis(),
    )
    .await;
    let mut request2 = make_list_request(Some(resp1.pos.clone()));
    request2.extensions = Some(serde_json::json!({ "sticky_events": { "enabled": true, "pos": pos1 } }));
    let resp2 = service.sync(&user_id, "DEV1", request2).await.unwrap();
    assert!(
        resp2.extensions.as_ref().and_then(|extensions| extensions.get("sticky_events")).is_none(),
        "同一 pos 的第二次同步不应重复下发 sticky_events，got: {:?}",
        resp2.extensions
    );

    // 置顶变化会推进 revision：下一次同 pos 请求只回这一条增量。
    sticky.set_is_sticky_event(&room_id, &user_id, "$p25_topic:localhost", "m.room.topic", true, None).await.unwrap();
    // 置顶写入本身不产生房间事件；补一条普通消息，让本次同步走"有新数据"分支。
    insert_wm_message_event(
        &pool,
        &format!("$p25_msg2_{suffix}:localhost"),
        &room_id,
        &user_id,
        current_timestamp_millis(),
    )
    .await;
    let mut request3 = make_list_request(Some(resp2.pos.clone()));
    request3.extensions = Some(serde_json::json!({ "sticky_events": { "enabled": true, "pos": pos1 } }));
    let resp3 = service.sync(&user_id, "DEV1", request3).await.unwrap();
    let sticky3 = resp3
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.get("sticky_events"))
        .unwrap_or_else(|| panic!("变化的置顶必须下发增量，got: {:?}", resp3.extensions));
    let entries3 = sticky3["rooms"][&room_id].as_array().expect("增量房间条目是数组");
    assert_eq!(entries3.len(), 1, "增量只应包含 revision 之后变化的条目，got: {entries3:?}");
    assert_eq!(entries3[0]["event_type"], "m.room.topic");
    assert_ne!(sticky3["pos"].as_str(), Some(pos1.as_str()), "pos 必须随 revision 前移");

    // 清除置顶（墓碑）后重新初始同步：墓碑只对增量有意义，初始同步必须剔除。
    sticky.set_is_sticky_event(&room_id, &user_id, "$p25_topic:localhost", "m.room.topic", false, None).await.unwrap();
    let mut request4 = make_list_request(None);
    request4.extensions = Some(serde_json::json!({ "sticky_events": { "enabled": true } }));
    let resp4 = service.sync(&user_id, "DEV1", request4).await.unwrap();
    let sticky4 = resp4
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.get("sticky_events"))
        .unwrap_or_else(|| panic!("仍有生效置顶时应下发扩展，got: {:?}", resp4.extensions));
    let event_types4: Vec<&str> = sticky4["rooms"][&room_id]
        .as_array()
        .expect("房间条目是数组")
        .iter()
        .filter_map(|entry| entry["event_type"].as_str())
        .collect();
    assert_eq!(event_types4, vec!["m.room.message"], "初始同步不得下发墓碑，got: {sticky4:?}");
}

/// PERF-13：内联的 room `sticky_events` 字段改由批量预取填充后，多房间响应的
/// 去重 / 本人行覆盖 / 空房省略语义必须不变。
#[tokio::test]
async fn test_perf13_inline_room_sticky_events_are_prefetched_without_semantic_drift() {
    let pool = crate::require_test_pool().await;
    let service = create_service_with_sticky(&pool);
    let suffix = unique_id();
    let user_id = format!("@perf13_sticky_{suffix}:localhost");
    let room_a = format!("!perf13_a_{suffix}:localhost");
    let room_b = format!("!perf13_b_{suffix}:localhost");
    let room_c = format!("!perf13_c_{suffix}:localhost");

    for room in [&room_a, &room_b, &room_c] {
        seed_membership(&pool, &user_id, room, "join").await;
    }

    let sticky = StickyEventStorage::new(pool.clone());
    sticky
        .set_is_sticky_event(&room_a, "remote.example", "$perf13_a_origin:localhost", "m.room.message", true, None)
        .await
        .unwrap();
    sticky
        .set_is_sticky_event(&room_a, &user_id, "$perf13_a_own:localhost", "m.room.message", true, None)
        .await
        .unwrap();
    sticky
        .set_is_sticky_event(&room_a, &user_id, "$perf13_a_topic:localhost", "m.room.topic", true, None)
        .await
        .unwrap();
    sticky
        .set_is_sticky_event(&room_b, &user_id, "$perf13_b_msg:localhost", "m.room.message", true, None)
        .await
        .unwrap();

    let resp = service.sync(&user_id, "DEV1", make_list_request(None)).await.unwrap();
    let rooms = joined_rooms(&resp);

    let room_a_json = rooms
        .get(&room_a)
        .unwrap_or_else(|| panic!("room A must be in response, keys: {:?}", rooms.keys().collect::<Vec<_>>()));
    let a_sticky = room_a_json
        .get("sticky_events")
        .and_then(|value| value.as_array())
        .expect("room A must carry inline sticky_events");
    assert_eq!(a_sticky.len(), 2, "one pin per event_type with user row override, got: {a_sticky:?}");
    let own = a_sticky.iter().find(|entry| entry["event_type"] == "m.room.message").expect("message pin");
    assert_eq!(own["event_id"], "$perf13_a_own:localhost");
    assert_eq!(own["is_sticky"], true);
    let topic = a_sticky.iter().find(|entry| entry["event_type"] == "m.room.topic").expect("topic pin");
    assert_eq!(topic["event_id"], "$perf13_a_topic:localhost");

    let b_sticky = rooms
        .get(&room_b)
        .and_then(|room| room.get("sticky_events"))
        .and_then(|value| value.as_array())
        .expect("room B must carry inline sticky_events");
    assert_eq!(b_sticky.len(), 1);
    assert_eq!(b_sticky[0]["event_id"], "$perf13_b_msg:localhost");

    let c_sticky = rooms.get(&room_c).and_then(|room| room.get("sticky_events"));
    assert!(c_sticky.is_none(), "room without live pins must omit sticky_events, got: {c_sticky:?}");
}
