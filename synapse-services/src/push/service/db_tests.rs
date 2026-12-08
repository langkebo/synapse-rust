//! `push/service.rs` 的 DB 测试（从原文件拆出，满足文件行数棘轮）。

use super::*;
use crate::push::providers::FcmProviderConfig;
use crate::test_utils;
use synapse_storage::push_notification::{PushNotificationStorage, RegisterDeviceRequest};
use wiremock::matchers::{header, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn test_pool() -> Arc<sqlx::PgPool> {
    test_utils::prepare_isolated_test_pool()
        .await
        .expect("isolated test pool must be available - a swallowed error here surfaces later as an unrelated failure")
}

fn storage_for(pool: &Arc<sqlx::PgPool>) -> Arc<synapse_storage::push_notification::PushNotificationStorage> {
    Arc::new(PushNotificationStorage::new(pool))
}

/// Inserts a minimal `users` row. `push_device` has an FK to `users`, and
/// `push_config.user_id` must satisfy the generated `ck_*_user_id_format`
/// check, so both fixtures need a real-looking user.
async fn ensure_user(pool: &sqlx::PgPool, user_id: &str) {
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $2, $3) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(user_id.trim_start_matches('@').split(':').next().unwrap_or("push"))
    .bind(synapse_common::current_timestamp_millis())
    .execute(pool)
    .await
    .expect("seeding the users row must succeed");
}

/// Inserts a minimal `rooms` row. `notifications.room_id` carries
/// `fk_notifications_room → rooms(room_id)`, so a fixture that records a
/// room-scoped notification must seed the parent room first or the insert fails
/// with 23503 (`Key (room_id)=(!…:test) is not present in table "rooms"`).
/// Mirrors `synapse-storage`'s `db_tests::seed_room`.
async fn ensure_room(pool: &sqlx::PgPool, room_id: &str) {
    sqlx::query(
        "INSERT INTO rooms (room_id, room_version, is_public, creator, created_ts) \
         VALUES ($1, '12', false, '@push_creator:test.com', $2) ON CONFLICT (room_id) DO NOTHING",
    )
    .bind(room_id)
    .bind(synapse_common::current_timestamp_millis())
    .execute(pool)
    .await
    .expect("seeding the rooms row must succeed");
}

/// Seeds one global `push_config` row through the storage API — the same path the
/// admin config endpoint uses, so the fixtures cannot drift from the real schema.
async fn set_push_config(
    storage: &Arc<synapse_storage::push_notification::PushNotificationStorage>,
    key: &str,
    value: &str,
) {
    storage.set_config(key, value).await.expect("seeding push_config must succeed");
}

/// Reads back the persisted delivery log for a user. This is the evidence that
/// `push_notification_log` accepts the row at all (it has a NOT NULL `created_ts`
/// without a default).
async fn log_provider_response(pool: &sqlx::PgPool, user_id: &str) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT provider_response FROM push_notification_log WHERE user_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("the notification log row must exist")
}

async fn queue_row(pool: &sqlx::PgPool, user_id: &str) -> (String, Option<String>) {
    sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT status, error_message FROM push_notification_queue WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("the queued notification row must exist")
}

fn send_request(user_id: &str, device_id: &str) -> SendNotificationRequest {
    SendNotificationRequest {
        user_id: user_id.to_string(),
        device_id: Some(device_id.to_string()),
        event_id: Some("$push_event".to_string()),
        room_id: Some("!push_room:test".to_string()),
        notification_type: Some("m.room.message".to_string()),
        title: "hello".to_string(),
        body: "world".to_string(),
        data: None,
        priority: None,
    }
}

/// `initialize_providers` must actually build a provider for every push type
/// that `push_config` enables — this is what the container wiring relies on.
#[tokio::test]
async fn initialize_providers_builds_every_enabled_provider() {
    let pool = test_pool().await;
    let storage = storage_for(&pool);

    set_push_config(&storage, "fcm.enabled", "true").await;
    set_push_config(&storage, "fcm.api_key", "test-fcm-key").await;
    set_push_config(&storage, "apns.enabled", "true").await;
    set_push_config(&storage, "apns.topic", "com.example.app").await;
    set_push_config(&storage, "webpush.enabled", "true").await;
    set_push_config(&storage, "webpush.vapid_public_key", "public").await;
    set_push_config(&storage, "webpush.vapid_private_key", "private").await;

    let service = PushNotificationService::new(storage);
    assert!(service.initialized_providers().is_empty(), "providers must start unset");

    service.initialize_providers().await.expect("initialize_providers must succeed");

    assert_eq!(service.initialized_providers(), vec!["fcm", "apns", "webpush"]);
}

/// Disabled push types must stay unset (and therefore be skipped at delivery
/// time) instead of being constructed from a stale credential row.
#[tokio::test]
async fn initialize_providers_leaves_disabled_providers_unset() {
    let pool = test_pool().await;
    let storage = storage_for(&pool);

    set_push_config(&storage, "fcm.enabled", "false").await;
    set_push_config(&storage, "fcm.api_key", "stale-key").await;

    let service = PushNotificationService::new(storage);
    service.initialize_providers().await.expect("initialize_providers must succeed");

    assert!(service.initialized_providers().is_empty(), "a disabled provider must not be built");
}

/// D-68：`send_notification` 就是通知记录层缺失的**生产写入者** —— 服务端决定
/// 推送时，同一次调用必须在 `notifications` 里留下**一条**可被
/// `GET /_matrix/client/v3/notifications` 读到的记录（此前该表只有测试夹具写过）。
#[tokio::test]
async fn send_notification_records_a_notification_row() {
    let pool = test_pool().await;
    let storage = storage_for(&pool);

    let user_id = format!("@push_{}:test.com", uuid::Uuid::new_v4());
    ensure_user(&pool, &user_id).await;
    ensure_room(&pool, "!notif_room:test").await;
    let device_id = "NOTIFDEVICE";
    storage
        .register_device(RegisterDeviceRequest {
            user_id: user_id.clone(),
            device_id: device_id.to_string(),
            push_token: "notif-token".to_string(),
            push_type: "fcm".to_string(),
            app_id: Some("com.example.app".to_string()),
            platform: None,
            platform_version: None,
            app_version: None,
            locale: None,
            timezone: None,
            metadata: None,
        })
        .await
        .expect("register_device");

    let push_store: Arc<dyn synapse_storage::push::PushStoreApi> =
        Arc::new(synapse_storage::push::PushStorage::new(pool.clone()));
    let service = PushNotificationService::new(storage).with_push_store(push_store.clone());

    let mut request = send_request(&user_id, device_id);
    request.event_id = Some("$notif_ev".to_string());
    request.room_id = Some("!notif_room:test".to_string());
    service.send_notification(request).await.expect("send_notification must succeed");

    let rows = push_store
        .get_notifications(&user_id, &synapse_storage::push::NotificationPageQuery::first(10))
        .await
        .expect("get_notifications");
    assert_eq!(rows.len(), 1, "the push decision must be recorded exactly once");
    assert_eq!(rows[0].event_id.as_deref(), Some("$notif_ev"));
    assert_eq!(rows[0].room_id.as_deref(), Some("!notif_room:test"));
    assert_eq!(rows[0].is_read, Some(false));
}

/// The real delivery path: `process_pending_notifications` must reach the
/// provider's HTTP call and record the notification as sent.
#[tokio::test]
async fn process_pending_notifications_delivers_through_the_provider() {
    let pool = test_pool().await;
    let storage = storage_for(&pool);

    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("authorization", "key=test-fcm-key"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .expect(1)
        .mount(&mock_server)
        .await;

    let user_id = format!("@push_{}:test.com", uuid::Uuid::new_v4());
    ensure_user(&pool, &user_id).await;
    let device_id = "PUSHDEVICE";
    storage
        .register_device(RegisterDeviceRequest {
            user_id: user_id.clone(),
            device_id: device_id.to_string(),
            push_token: "device-token".to_string(),
            push_type: "fcm".to_string(),
            app_id: Some("com.example.app".to_string()),
            platform: None,
            platform_version: None,
            app_version: None,
            locale: None,
            timezone: None,
            metadata: None,
        })
        .await
        .expect("register_device must succeed");

    let fcm = Arc::new(FcmProvider::new(FcmProviderConfig {
        api_key: "test-fcm-key".to_string(),
        endpoint: format!("{}/fcm/send", mock_server.uri()),
        ..Default::default()
    }));
    let service = PushNotificationService::new(storage).with_fcm_provider(fcm);

    service.send_notification(send_request(&user_id, device_id)).await.expect("queueing must succeed");

    let processed = service.process_pending_notifications(10).await.expect("processing must succeed");
    assert_eq!(processed, 1, "the notification must be delivered, not skipped");

    let requests = mock_server.received_requests().await.expect("wiremock must record requests");
    assert_eq!(requests.len(), 1, "the provider must be called exactly once");
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).expect("body must be JSON");
    assert_eq!(body["to"], "device-token");

    let (status, error) = queue_row(&pool, &user_id).await;
    assert_eq!(status, "sent", "the delivered notification must be marked sent: {error:?}");
    assert!(
        log_provider_response(&pool, &user_id).await.unwrap_or_default().contains("multicast_id"),
        "the provider response must be persisted in the delivery log"
    );
}

/// Fail closed: an enabled push type whose provider was never initialized must
/// surface a failure. The previous "fallback" reported a fake success and
/// marked notifications sent without sending anything.
#[tokio::test]
async fn enabled_but_uninitialized_provider_fails_instead_of_faking_success() {
    let pool = test_pool().await;
    let storage = storage_for(&pool);

    set_push_config(&storage, "fcm.enabled", "true").await;
    set_push_config(&storage, "fcm.api_key", "test-fcm-key").await;

    let user_id = format!("@push_{}:test.com", uuid::Uuid::new_v4());
    ensure_user(&pool, &user_id).await;
    storage
        .register_device(RegisterDeviceRequest {
            user_id: user_id.clone(),
            device_id: "PUSHDEVICE".to_string(),
            push_token: "device-token".to_string(),
            push_type: "fcm".to_string(),
            app_id: Some("com.example.app".to_string()),
            platform: None,
            platform_version: None,
            app_version: None,
            locale: None,
            timezone: None,
            metadata: None,
        })
        .await
        .expect("register_device must succeed");

    // Deliberately no `.with_fcm_provider(...)` and no `initialize_providers()`.
    let service = PushNotificationService::new(storage);
    service.send_notification(send_request(&user_id, "PUSHDEVICE")).await.expect("queueing must succeed");

    let processed = service.process_pending_notifications(10).await.expect("processing must not error out");
    assert_eq!(processed, 0, "an uninitialized provider must not report a delivery");

    let (status, error) = queue_row(&pool, &user_id).await;
    assert_ne!(status, "sent", "the notification must not be marked sent");
    assert!(
        error.unwrap_or_default().contains("not initialized"),
        "the misconfiguration must be recorded on the queue row"
    );
}

/// A disabled push type with a stale device registration is skipped rather
/// than retried forever.
#[tokio::test]
async fn disabled_provider_skips_without_retrying() {
    let pool = test_pool().await;
    let storage = storage_for(&pool);

    set_push_config(&storage, "fcm.enabled", "false").await;

    let user_id = format!("@push_{}:test.com", uuid::Uuid::new_v4());
    ensure_user(&pool, &user_id).await;
    storage
        .register_device(RegisterDeviceRequest {
            user_id: user_id.clone(),
            device_id: "PUSHDEVICE".to_string(),
            push_token: "device-token".to_string(),
            push_type: "fcm".to_string(),
            app_id: Some("com.example.app".to_string()),
            platform: None,
            platform_version: None,
            app_version: None,
            locale: None,
            timezone: None,
            metadata: None,
        })
        .await
        .expect("register_device must succeed");

    let service = PushNotificationService::new(storage);
    service.send_notification(send_request(&user_id, "PUSHDEVICE")).await.expect("queueing must succeed");

    let processed = service.process_pending_notifications(10).await.expect("processing must succeed");
    assert_eq!(processed, 1, "a disabled provider is a skip, not a failure");
    assert_eq!(queue_row(&pool, &user_id).await.0, "sent");
}

/// Operators must be able to configure providers without hand-written SQL: the
/// storage API is the only writer and round-trips keys, values and deletions.
#[tokio::test]
async fn push_config_round_trips_through_the_storage_api() {
    let pool = test_pool().await;
    let storage = storage_for(&pool);

    assert!(storage.list_config().await.expect("list must succeed").is_empty(), "config must start empty");

    storage.set_config("fcm.enabled", "true").await.expect("set must succeed");
    let entry = storage.set_config("fcm.api_key", "key-1").await.expect("set must succeed");
    assert_eq!(entry.config_key, "fcm.api_key");
    assert_eq!(entry.config_value, "key-1");
    assert!(entry.updated_ts.is_some(), "updated_ts must be stamped");

    // Second write updates in place rather than duplicating the key.
    storage.set_config("fcm.api_key", "key-2").await.expect("update must succeed");
    let listed = storage.list_config().await.expect("list must succeed");
    assert_eq!(listed.len(), 2, "the key must be upserted, not duplicated: {listed:?}");
    assert_eq!(storage.get_config("fcm.api_key").await.expect("get must succeed").as_deref(), Some("key-2"));

    assert!(storage.delete_config("fcm.api_key").await.expect("delete must succeed"));
    assert!(!storage.delete_config("fcm.api_key").await.expect("second delete must succeed"));
    assert_eq!(storage.get_config("fcm.api_key").await.expect("get must succeed"), None);
}

/// A config change must take effect without restarting the homeserver: the
/// service is shared as an `Arc`, so providers are rebuilt in place.
#[tokio::test]
async fn config_changes_reload_providers_without_a_restart() {
    let pool = test_pool().await;
    let storage = storage_for(&pool);
    let service = PushNotificationService::new(storage.clone());

    service.initialize_providers().await.expect("initialization must succeed");
    assert!(service.initialized_providers().is_empty(), "nothing is configured yet");

    set_push_config(&storage, "fcm.enabled", "true").await;
    set_push_config(&storage, "fcm.api_key", "key-1").await;
    service.initialize_providers().await.expect("reload must succeed");
    assert_eq!(service.initialized_providers(), vec!["fcm"], "the change must apply in place");

    set_push_config(&storage, "fcm.enabled", "false").await;
    service.initialize_providers().await.expect("reload must succeed");
    assert!(service.initialized_providers().is_empty(), "disabling must drop the provider again");
}

/// A blank credential must not build a provider: `FcmProvider` treats an empty
/// API key as disabled and would then report every send as successful.
#[tokio::test]
async fn blank_credentials_do_not_build_a_provider() {
    let pool = test_pool().await;
    let storage = storage_for(&pool);

    set_push_config(&storage, "fcm.enabled", "true").await;
    set_push_config(&storage, "fcm.api_key", "   ").await;

    let service = PushNotificationService::new(storage);
    service.initialize_providers().await.expect("initialization must succeed");
    assert!(
        service.initialized_providers().is_empty(),
        "a whitespace-only credential counts as unset, not as a working provider"
    );
}
