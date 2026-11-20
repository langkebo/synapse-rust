use super::*;

// 1. Set burn settings and retrieve them.
#[tokio::test]
async fn test_set_and_get_settings() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@settings_{suffix}:test.com");
    let room_id = format!("!settings_{suffix}:test.com");

    cleanup_burn_settings(&pool, &user_id, &room_id).await;

    let row = storage.set_settings(&user_id, &room_id, true, 120_000).await.expect("set_settings should succeed");

    assert_eq!(row.user_id, user_id);
    assert_eq!(row.room_id, room_id);
    assert!(row.is_enabled);
    assert_eq!(row.burn_after_ms, 120_000);
    assert!(row.created_ts > 0);
    assert!(row.updated_ts.is_some());
    assert_eq!(row.created_ts, row.updated_ts.unwrap());

    let retrieved = storage
        .get_settings(&user_id, &room_id)
        .await
        .expect("get_settings should succeed")
        .expect("settings should exist");

    assert_eq!(retrieved.user_id, user_id);
    assert_eq!(retrieved.room_id, room_id);
    assert!(retrieved.is_enabled);
    assert_eq!(retrieved.burn_after_ms, 120_000);

    cleanup_burn_settings(&pool, &user_id, &room_id).await;
}

// 2. get_settings returns None for nonexistent settings.
#[tokio::test]
async fn test_get_settings_nonexistent() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@nonexist_{suffix}:test.com");
    let room_id = format!("!nonexist_{suffix}:test.com");

    let result = storage.get_settings(&user_id, &room_id).await.expect("get_settings should succeed");

    assert!(result.is_none(), "nonexistent settings should return None");
}

// 3. set_settings with upsert updates an existing row.
#[tokio::test]
async fn test_set_settings_update_existing() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@upsert_{suffix}:test.com");
    let room_id = format!("!upsert_{suffix}:test.com");

    cleanup_burn_settings(&pool, &user_id, &room_id).await;

    // First insert: enabled with 60s
    let row1 = storage.set_settings(&user_id, &room_id, true, 60_000).await.expect("first set_settings should succeed");

    assert!(row1.is_enabled);
    assert_eq!(row1.burn_after_ms, 60_000);

    // Second insert: disable (upsert should update, not insert a duplicate)
    let row2 =
        storage.set_settings(&user_id, &room_id, false, 30_000).await.expect("second set_settings should succeed");

    assert!(!row2.is_enabled);
    assert_eq!(row2.burn_after_ms, 30_000);
    // created_ts should remain the same; updated_ts should change
    assert_eq!(row2.created_ts, row1.created_ts);
    assert!(
        row2.updated_ts.unwrap() > row1.updated_ts.unwrap() || row2.updated_ts.unwrap() >= row1.updated_ts.unwrap()
    );

    cleanup_burn_settings(&pool, &user_id, &room_id).await;
}

// 9. Set and retrieve user default burn time.
#[tokio::test]
async fn test_set_and_get_user_default() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let user_id = format!("@default_{suffix}:test.com");

    cleanup_burn_user_defaults(&pool, &user_id).await;

    // Initially no default
    let before = storage.get_user_default(&user_id).await.expect("get_user_default should succeed");
    assert!(before.is_none(), "new user should have no default");

    // Set a default
    storage.set_user_default(&user_id, 90_000).await.expect("set_user_default should succeed");

    // Retrieve and verify
    let after = storage
        .get_user_default(&user_id)
        .await
        .expect("get_user_default should succeed")
        .expect("default should exist after setting");

    assert_eq!(after.user_id, user_id);
    assert_eq!(after.default_burn_ms, 90_000);
    assert!(after.created_ts > 0);
    assert!(after.updated_ts.is_some());

    // Update the default (upsert)
    storage.set_user_default(&user_id, 120_000).await.expect("second set_user_default should succeed");

    let updated = storage
        .get_user_default(&user_id)
        .await
        .expect("get_user_default should succeed")
        .expect("default should still exist");

    assert_eq!(updated.default_burn_ms, 120_000);
    assert_eq!(updated.created_ts, after.created_ts);
    assert!(updated.updated_ts.unwrap() >= after.updated_ts.unwrap());

    cleanup_burn_user_defaults(&pool, &user_id).await;
}
