//! `pushers` 表的 upsert / 查询 / 删除用例。

use super::*;

// ── pushers tests ────────────────────────────────────────────────────

#[tokio::test]
async fn test_upsert_and_get_pushers_with_device_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let device_id = "device1";
    let pushkey = "pushkey1";
    let now = current_timestamp_millis();

    cleanup_pushers(&pool, &user_id).await;

    storage
        .upsert_pusher(&user_id, device_id, pushkey, "http", "app.id", "My App", "My Device", &None, "en", &None, now)
        .await
        .expect("upsert_pusher should succeed");

    let rows = storage.get_pushers(&user_id, Some(device_id)).await.expect("get_pushers should succeed");
    assert!(!rows.is_empty(), "should return at least one pusher");

    let row = &rows[0];
    assert_eq!(row.pushkey, "pushkey1");
    assert_eq!(row.device_id, device_id);

    cleanup_pushers(&pool, &user_id).await;
}

#[tokio::test]
async fn test_get_pushers_filters_by_specific_device_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");

    cleanup_pushers(&pool, &user_id).await;

    let now = current_timestamp_millis();
    storage
        .upsert_pusher(&user_id, "d1", "pk1", "http", "app.id", "App", "Dev", &None, "en", &None, now)
        .await
        .expect("upsert d1 should succeed");
    storage
        .upsert_pusher(&user_id, "d2", "pk2", "http", "app.id", "App", "Dev", &None, "en", &None, now)
        .await
        .expect("upsert d2 should succeed");

    // Filtering by a specific device_id should return only that pusher
    let rows_d1 = storage.get_pushers(&user_id, Some("d1")).await.expect("get_pushers with Some(d1) should succeed");
    assert_eq!(rows_d1.len(), 1, "should return exactly one pusher for d1");
    assert_eq!(rows_d1[0].device_id, "d1");

    let rows_d2 = storage.get_pushers(&user_id, Some("d2")).await.expect("get_pushers with Some(d2) should succeed");
    assert_eq!(rows_d2.len(), 1, "should return exactly one pusher for d2");
    assert_eq!(rows_d2[0].device_id, "d2");

    cleanup_pushers(&pool, &user_id).await;
}

#[tokio::test]
async fn test_get_pushers_with_none_device_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");

    cleanup_pushers(&pool, &user_id).await;

    let now = current_timestamp_millis();
    storage
        .upsert_pusher(&user_id, "d1", "pk1", "http", "app.id", "App", "Dev", &None, "en", &None, now)
        .await
        .expect("upsert should succeed");

    // When device_id is None, it binds as SQL NULL, and
    // `device_id IS NOT DISTINCT FROM NULL` only matches rows
    // where device_id IS NULL. Since the column is NOT NULL,
    // this currently returns zero rows.
    let rows = storage.get_pushers(&user_id, None).await.expect("get_pushers with None should succeed");
    assert!(rows.is_empty(), "None device_id currently returns empty result set");

    cleanup_pushers(&pool, &user_id).await;
}

#[tokio::test]
async fn test_get_pushers_returns_empty_for_unknown_user() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@unknown");

    let rows = storage.get_pushers(&user_id, None).await.expect("get_pushers should succeed");
    assert!(rows.is_empty(), "unknown user should have no pushers");
}

#[tokio::test]
async fn test_upsert_pusher_updates_existing() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let device_id = "dev_update";
    let pushkey = "pk_update";
    let now = current_timestamp_millis();

    cleanup_pushers(&pool, &user_id).await;

    // Insert initial
    storage
        .upsert_pusher(&user_id, device_id, pushkey, "http", "app.id", "App1", "Dev1", &None, "en", &None, now)
        .await
        .expect("first upsert should succeed");

    // Update with new app_display_name
    let now2 = now + 1000;
    storage
        .upsert_pusher(&user_id, device_id, pushkey, "http", "app.id", "App2", "Dev2", &None, "en", &None, now2)
        .await
        .expect("second upsert should succeed");

    let rows = storage.get_pushers(&user_id, Some(device_id)).await.expect("get_pushers should succeed");
    assert_eq!(rows.len(), 1, "should still have exactly one pusher after upsert");
    assert_eq!(rows[0].app_display_name, "App2");

    cleanup_pushers(&pool, &user_id).await;
}

#[tokio::test]
async fn test_delete_pusher() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");
    let device_id = "dev_del";
    let pushkey = "pk_del";
    let now = current_timestamp_millis();

    cleanup_pushers(&pool, &user_id).await;

    storage
        .upsert_pusher(&user_id, device_id, pushkey, "http", "app.id", "App", "Dev", &None, "en", &None, now)
        .await
        .expect("upsert should succeed");

    storage.delete_pusher(&user_id, device_id, pushkey).await.expect("delete_pusher should succeed");

    let rows = storage.get_pushers(&user_id, Some(device_id)).await.expect("get_pushers should succeed");
    assert!(rows.is_empty(), "pusher should be deleted");

    cleanup_pushers(&pool, &user_id).await;
}

#[tokio::test]
async fn test_delete_pusher_nonexistent_does_not_error() {
    let (_isolated, pool) = test_pool().await;
    let storage = PushStorage::new(Arc::clone(&pool));
    let user_id = unique_user_id("@test");

    storage
        .delete_pusher(&user_id, "no_dev", "no_pk")
        .await
        .expect("delete_pusher on non-existent row should not error");
}
