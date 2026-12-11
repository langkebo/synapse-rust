//! `BeaconStorage` 的 BeaconInfo CRUD 数据库测试。

use super::db_tests_support::*;
use super::*;

// --- BeaconInfo CRUD tests ---

#[tokio::test]
async fn test_create_and_get_beacon_info() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let event_id = unique_event_id();
    let created_ts: i64 = 1700000000000;
    let timeout: i64 = 3_600_000;

    let params = CreateBeaconInfoParams {
        room_id: room_id.clone(),
        event_id: event_id.clone(),
        state_key: "@alice:example.com".to_string(),
        sender: "@alice:example.com".to_string(),
        description: Some("Test beacon".to_string()),
        timeout,
        is_live: true,
        asset_type: "m.self".to_string(),
        created_ts,
    };

    let created = storage.create_beacon_info(params).await.expect("create_beacon_info should succeed");

    assert_eq!(created.room_id, room_id);
    assert_eq!(created.event_id, event_id);
    assert_eq!(created.sender, "@alice:example.com");
    assert_eq!(created.description.as_deref(), Some("Test beacon"));
    assert_eq!(created.timeout, timeout);
    assert!(created.is_live);
    assert_eq!(created.asset_type, "m.self");
    assert_eq!(created.created_ts, created_ts);
    assert_eq!(created.expires_at, Some(created_ts + timeout));
    assert!(created.id > 0);

    let fetched = storage
        .get_beacon_info(&room_id, &event_id)
        .await
        .expect("get_beacon_info query should succeed")
        .expect("beacon_info should be found");

    assert_eq!(fetched.id, created.id);
    assert_eq!(fetched.event_id, event_id);
}

#[tokio::test]
async fn test_get_beacon_info_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));

    let result =
        storage.get_beacon_info("!nonexistent:example.com", "$nonexistent").await.expect("query should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_get_beacon_info_by_state_key_ordering() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let state_key = format!("@alice_{}:example.com", uuid::Uuid::new_v4());

    // Create two beacons with same state_key, different created_ts
    storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.clone(),
            event_id: format!("$older_{}", uuid::Uuid::new_v4()),
            state_key: state_key.clone(),
            sender: "@alice:example.com".to_string(),
            description: None,
            timeout: 3_600_000,
            is_live: true,
            asset_type: "m.self".to_string(),
            created_ts: 1000,
        })
        .await
        .unwrap();

    storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.clone(),
            event_id: format!("$newer_{}", uuid::Uuid::new_v4()),
            state_key: state_key.clone(),
            sender: "@alice:example.com".to_string(),
            description: None,
            timeout: 3_600_000,
            is_live: true,
            asset_type: "m.self".to_string(),
            created_ts: 2000,
        })
        .await
        .unwrap();

    let results = storage.get_beacon_info_by_state_key(&room_id, &state_key).await.expect("query should succeed");

    assert_eq!(results.len(), 2);
    // ORDER BY created_ts DESC — newest first
    assert_eq!(results[0].created_ts, 2000);
    assert_eq!(results[1].created_ts, 1000);
}

#[tokio::test]
async fn test_get_active_beacons_filters_correctly() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let far_future = current_timestamp_millis() + 86_400_000; // 1 day from now

    // Active: is_live=true, expires_at in the future
    storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.clone(),
            event_id: format!("$active_{}", uuid::Uuid::new_v4()),
            state_key: "@active:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            description: None,
            timeout: 86_400_000,
            is_live: true,
            asset_type: "m.self".to_string(),
            created_ts: far_future - 86_400_000,
        })
        .await
        .unwrap();

    // Expired: is_live=true but expires_at in the past
    storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.clone(),
            event_id: format!("$expired_{}", uuid::Uuid::new_v4()),
            state_key: "@expired:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            description: None,
            timeout: 1,
            is_live: true,
            asset_type: "m.self".to_string(),
            created_ts: 1000, // expires_at = 1001, well in the past
        })
        .await
        .unwrap();

    // Not live: is_live=false
    storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.clone(),
            event_id: format!("$inactive_{}", uuid::Uuid::new_v4()),
            state_key: "@inactive:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            description: None,
            timeout: 3_600_000,
            is_live: false,
            asset_type: "m.self".to_string(),
            created_ts: 2000,
        })
        .await
        .unwrap();

    let active = storage.get_active_beacons(&room_id).await.expect("query should succeed");
    assert_eq!(active.len(), 1);
    assert!(active[0].event_id.contains("active"));
}

#[tokio::test]
async fn test_deactivate_beacons_by_state_key() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let state_key = format!("@bob_{}:example.com", uuid::Uuid::new_v4());

    let info = seed_beacon_info(&storage, &room_id, &format!("$evt_{}", uuid::Uuid::new_v4()), &state_key).await;
    assert!(info.is_live);

    let deactivated =
        storage.deactivate_beacons_by_state_key(&room_id, &state_key).await.expect("deactivate should succeed");

    assert_eq!(deactivated, 1, "should deactivate exactly 1 beacon");

    // Second call should affect 0 rows since it's already deactivated
    let second =
        storage.deactivate_beacons_by_state_key(&room_id, &state_key).await.expect("second deactivate should succeed");

    assert_eq!(second, 0, "already deactivated, should return 0");

    let fetched = storage.get_beacon_info(&room_id, &info.event_id).await.unwrap().unwrap();
    assert!(!fetched.is_live, "beacon should no longer be live");
}

#[tokio::test]
async fn test_update_beacon_info_collesce_behavior() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let event_id = unique_event_id();

    let created = seed_beacon_info(&storage, &room_id, &event_id, "@charlie:example.com").await;
    assert!(created.is_live);
    assert_eq!(created.timeout, 3_600_000);

    // Update with new timeout — expires_at should be recalculated
    let updated = storage
        .update_beacon_info(&room_id, &event_id, true, Some(7_200_000))
        .await
        .expect("update should succeed")
        .expect("should return a record");

    assert_eq!(updated.timeout, 7_200_000);
    assert!(updated.is_live);
    assert!(updated.expires_at.is_some());

    // Update with is_live=false, None timeout — timeout/expires_at should be COALESCEd (keep old values)
    let updated2 = storage
        .update_beacon_info(&room_id, &event_id, false, None)
        .await
        .expect("update should succeed")
        .expect("should return a record");

    assert!(!updated2.is_live);
    assert_eq!(updated2.timeout, 7_200_000, "timeout should be preserved via COALESCE");
}

#[tokio::test]
async fn test_delete_beacon_info() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let event_id = unique_event_id();

    seed_beacon_info(&storage, &room_id, &event_id, "@dave:example.com").await;

    let deleted = storage.delete_beacon_info(&room_id, &event_id).await.expect("delete should succeed");

    assert!(deleted, "should return true when row is deleted");

    // Verify it's gone
    let fetched = storage.get_beacon_info(&room_id, &event_id).await.unwrap();
    assert!(fetched.is_none());

    // Deleting again should return false
    let deleted_again = storage.delete_beacon_info(&room_id, &event_id).await.expect("second delete should succeed");

    assert!(!deleted_again, "should return false when no row exists");
}
