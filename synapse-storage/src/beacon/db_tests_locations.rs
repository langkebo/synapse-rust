//! `BeaconStorage` 的 BeaconLocation 与清理相关数据库测试。

use super::db_tests_support::*;
use super::*;

// --- BeaconLocation tests ---

#[tokio::test]
async fn test_create_and_get_beacon_locations() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let beacon_event_id = unique_event_id();

    // Need beacon_info first — create_beacon_location calls update_beacon_expiry internally
    seed_beacon_info(&storage, &room_id, &beacon_event_id, "@alice:example.com").await;

    // Create two locations with different timestamps
    let loc1 = storage
        .create_beacon_location(CreateBeaconLocationParams {
            room_id: room_id.clone(),
            event_id: format!("$loc1_{}", uuid::Uuid::new_v4()),
            beacon_info_id: beacon_event_id.clone(),
            sender: "@alice:example.com".to_string(),
            uri: "geo:51.5008,0.1247;u=35".to_string(),
            description: Some("London".to_string()),
            timestamp: 2000,
            accuracy: Some(35),
            created_ts: 2000,
        })
        .await
        .expect("first location should be created");

    let loc2 = storage
        .create_beacon_location(CreateBeaconLocationParams {
            room_id: room_id.clone(),
            event_id: format!("$loc2_{}", uuid::Uuid::new_v4()),
            beacon_info_id: beacon_event_id.clone(),
            sender: "@alice:example.com".to_string(),
            uri: "geo:48.8566,2.3522;u=50".to_string(),
            description: Some("Paris".to_string()),
            timestamp: 3000,
            accuracy: Some(50),
            created_ts: 3000,
        })
        .await
        .expect("second location should be created");

    assert_eq!(loc1.uri, "geo:51.5008,0.1247;u=35");
    assert_eq!(loc2.uri, "geo:48.8566,2.3522;u=50");

    // get_beacon_locations — ORDER BY timestamp DESC
    let locations =
        storage.get_beacon_locations_in_room(&beacon_event_id, None, Some(10)).await.expect("query should succeed");
    assert_eq!(locations.len(), 2);
    assert_eq!(locations[0].timestamp, 3000, "newest first");
    assert_eq!(locations[1].timestamp, 2000);

    // Limit
    let limited =
        storage.get_beacon_locations_in_room(&beacon_event_id, None, Some(1)).await.expect("query should succeed");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].timestamp, 3000);
}

#[tokio::test]
async fn test_get_latest_location() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let beacon_event_id = unique_event_id();

    seed_beacon_info(&storage, &room_id, &beacon_event_id, "@alice:example.com").await;

    storage
        .create_beacon_location(CreateBeaconLocationParams {
            room_id: room_id.clone(),
            event_id: format!("$loc_old_{}", uuid::Uuid::new_v4()),
            beacon_info_id: beacon_event_id.clone(),
            sender: "@alice:example.com".to_string(),
            uri: "geo:51.5008,0.1247;u=35".to_string(),
            description: None,
            timestamp: 1000,
            accuracy: None,
            created_ts: 1000,
        })
        .await
        .unwrap();

    storage
        .create_beacon_location(CreateBeaconLocationParams {
            room_id: room_id.clone(),
            event_id: format!("$loc_new_{}", uuid::Uuid::new_v4()),
            beacon_info_id: beacon_event_id.clone(),
            sender: "@alice:example.com".to_string(),
            uri: "geo:40.7128,-74.0060;u=10".to_string(),
            description: None,
            timestamp: 5000,
            accuracy: None,
            created_ts: 5000,
        })
        .await
        .unwrap();

    let latest = storage
        .get_latest_location(&beacon_event_id)
        .await
        .expect("query should succeed")
        .expect("should find a location");
    assert_eq!(latest.timestamp, 5000);
    assert_eq!(latest.uri, "geo:40.7128,-74.0060;u=10");

    // Nonexistent beacon_info_id
    let none = storage.get_latest_location("$nonexistent").await.expect("query should succeed");
    assert!(none.is_none());
}

// --- Counting tests ---

#[tokio::test]
async fn test_count_locations_in_room_since() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let beacon_event_id = unique_event_id();

    seed_beacon_info(&storage, &room_id, &beacon_event_id, "@alice:example.com").await;

    // Create 3 locations
    for i in 0..3 {
        storage
            .create_beacon_location(CreateBeaconLocationParams {
                room_id: room_id.clone(),
                event_id: format!("$loc_{}_{}", i, uuid::Uuid::new_v4()),
                beacon_info_id: beacon_event_id.clone(),
                sender: "@alice:example.com".to_string(),
                uri: format!("geo:{},{};u=10", 51.0 + i as f64, 0.0),
                description: None,
                timestamp: (i + 1) * 1000,
                accuracy: None,
                created_ts: (i + 1) * 1000,
            })
            .await
            .unwrap();
    }

    // All 3 since ts = 0
    let count_all = storage.count_locations_in_room_since(&room_id, 0).await.expect("query should succeed");
    assert_eq!(count_all, 3);

    // Only 2 since ts = 2000
    let count_since = storage.count_locations_in_room_since(&room_id, 2000).await.expect("query should succeed");
    assert_eq!(count_since, 2);

    // None since ts = 9999
    let count_none = storage.count_locations_in_room_since(&room_id, 9999).await.expect("query should succeed");
    assert_eq!(count_none, 0);
}

#[tokio::test]
async fn test_count_locations_in_room_by_sender_since() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let beacon_event_id = unique_event_id();

    seed_beacon_info(&storage, &room_id, &beacon_event_id, "@alice:example.com").await;

    // Alice: 2 locations
    for i in 0..2 {
        storage
            .create_beacon_location(CreateBeaconLocationParams {
                room_id: room_id.clone(),
                event_id: format!("$alice_{}_{}", i, uuid::Uuid::new_v4()),
                beacon_info_id: beacon_event_id.clone(),
                sender: "@alice:example.com".to_string(),
                uri: format!("geo:{},{};u=10", 51.0 + i as f64, 0.0),
                description: None,
                timestamp: (i + 1) * 1000,
                accuracy: None,
                created_ts: (i + 1) * 1000,
            })
            .await
            .unwrap();
    }

    // Bob: 1 location
    storage
        .create_beacon_location(CreateBeaconLocationParams {
            room_id: room_id.clone(),
            event_id: format!("$bob_{}", uuid::Uuid::new_v4()),
            beacon_info_id: beacon_event_id.clone(),
            sender: "@bob:example.com".to_string(),
            uri: "geo:48.8566,2.3522;u=50".to_string(),
            description: None,
            timestamp: 1500,
            accuracy: None,
            created_ts: 1500,
        })
        .await
        .unwrap();

    let alice_count = storage
        .count_locations_in_room_by_sender_since(&room_id, "@alice:example.com", 0)
        .await
        .expect("query should succeed");
    assert_eq!(alice_count, 2);

    let bob_count = storage
        .count_locations_in_room_by_sender_since(&room_id, "@bob:example.com", 0)
        .await
        .expect("query should succeed");
    assert_eq!(bob_count, 1);

    // No locations for unknown sender
    let unknown_count = storage
        .count_locations_in_room_by_sender_since(&room_id, "@unknown:example.com", 0)
        .await
        .expect("query should succeed");
    assert_eq!(unknown_count, 0);
}

// --- Combined / aggregate tests ---

#[tokio::test]
async fn test_get_beacon_with_locations() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let beacon_event_id = unique_event_id();

    seed_beacon_info(&storage, &room_id, &beacon_event_id, "@alice:example.com").await;

    storage
        .create_beacon_location(CreateBeaconLocationParams {
            room_id: room_id.clone(),
            event_id: format!("$loc_{}", uuid::Uuid::new_v4()),
            beacon_info_id: beacon_event_id.clone(),
            sender: "@alice:example.com".to_string(),
            uri: "geo:51.5008,0.1247;u=35".to_string(),
            description: None,
            timestamp: 5000,
            accuracy: None,
            created_ts: 5000,
        })
        .await
        .unwrap();

    let combined = storage
        .get_beacon_with_locations(&room_id, &beacon_event_id)
        .await
        .expect("query should succeed")
        .expect("should find beacon with locations");

    assert_eq!(combined.beacon_info.event_id, beacon_event_id);
    assert_eq!(combined.locations.len(), 1);
    assert_eq!(combined.locations[0].timestamp, 5000);

    // Nonexistent
    let none = storage.get_beacon_with_locations("!nonexistent", "$nonexistent").await.expect("query should succeed");
    assert!(none.is_none());
}

#[tokio::test]
async fn test_cleanup_expired_beacons() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();

    // Create an expired beacon: created_ts=1, timeout=1 => expires_at=2 (well in the past)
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
            created_ts: 1,
        })
        .await
        .unwrap();

    // Create a non-expired beacon: expires_at=null (timeout=0)
    storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.clone(),
            event_id: format!("$forever_{}", uuid::Uuid::new_v4()),
            state_key: "@forever:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            description: None,
            timeout: 0, // no expiry
            is_live: true,
            asset_type: "m.self".to_string(),
            created_ts: 1,
        })
        .await
        .unwrap();

    // Create a non-expired beacon: expires_at far in the future
    let far_future = current_timestamp_millis() + 86_400_000;
    storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.clone(),
            event_id: format!("$future_{}", uuid::Uuid::new_v4()),
            state_key: "@future:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            description: None,
            timeout: 86_400_000,
            is_live: true,
            asset_type: "m.self".to_string(),
            created_ts: far_future - 86_400_000,
        })
        .await
        .unwrap();

    // cleanup_expired_beacons is global — delete WHERE expires_at < now
    let deleted = storage.cleanup_expired_beacons().await.expect("cleanup should succeed");
    assert!(deleted >= 1, "should delete at least the expired beacon we just created");
}

#[tokio::test]
async fn test_get_room_beacons_with_and_without_expired() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let now = current_timestamp_millis();
    let one_day = 86_400_000i64;

    let active_event_id = format!("$active_{}", uuid::Uuid::new_v4());
    let expired_event_id = format!("$expired_{}", uuid::Uuid::new_v4());

    // Active beacon (expires in 1 day from now)
    storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.clone(),
            event_id: active_event_id.clone(),
            state_key: "@active:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            description: None,
            timeout: one_day,
            is_live: true,
            asset_type: "m.self".to_string(),
            created_ts: now,
        })
        .await
        .unwrap();

    // Expired beacon (expires_at = created_ts + timeout = 1 + 1 = 2, well in the past)
    storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.clone(),
            event_id: expired_event_id.clone(),
            state_key: "@expired:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            description: None,
            timeout: 1,
            is_live: true,
            asset_type: "m.self".to_string(),
            created_ts: 1,
        })
        .await
        .unwrap();

    // Without expired: only active
    let active_beacons = storage.get_room_beacons(&room_id, false).await.expect("query should succeed");
    assert_eq!(active_beacons.len(), 1);
    assert_eq!(active_beacons[0].beacon_info.event_id, active_event_id);

    // With expired: both
    let all_beacons = storage.get_room_beacons(&room_id, true).await.expect("query should succeed");
    assert_eq!(all_beacons.len(), 2);
}

#[tokio::test]
async fn test_get_beacon_locations_batch() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let beacon1_id = unique_event_id();
    let beacon2_id = unique_event_id();

    seed_beacon_info(&storage, &room_id, &beacon1_id, "@alice:example.com").await;
    seed_beacon_info(&storage, &room_id, &beacon2_id, "@bob:example.com").await;

    // Locations for beacon1
    for i in 0..2 {
        storage
            .create_beacon_location(CreateBeaconLocationParams {
                room_id: room_id.clone(),
                event_id: format!("$b1_loc_{}_{}", i, uuid::Uuid::new_v4()),
                beacon_info_id: beacon1_id.clone(),
                sender: "@alice:example.com".to_string(),
                uri: format!("geo:{},{};u=10", 51.0 + i as f64, 0.0),
                description: None,
                timestamp: (i + 1) * 1000,
                accuracy: None,
                created_ts: (i + 1) * 1000,
            })
            .await
            .unwrap();
    }

    // Locations for beacon2
    for i in 0..3 {
        storage
            .create_beacon_location(CreateBeaconLocationParams {
                room_id: room_id.clone(),
                event_id: format!("$b2_loc_{}_{}", i, uuid::Uuid::new_v4()),
                beacon_info_id: beacon2_id.clone(),
                sender: "@bob:example.com".to_string(),
                uri: format!("geo:{},{};u=10", 48.0 + i as f64, 2.0),
                description: None,
                timestamp: (i + 1) * 500,
                accuracy: None,
                created_ts: (i + 1) * 500,
            })
            .await
            .unwrap();
    }

    let ids = vec![beacon1_id.clone(), beacon2_id.clone()];
    let batch = storage.get_beacon_locations_batch(&ids, Some(5)).await.expect("batch query should succeed");

    assert_eq!(batch.len(), 2, "should return entries for both beacon_info_ids");
    assert_eq!(batch.get(&beacon1_id).map(|v| v.len()), Some(2));
    assert_eq!(batch.get(&beacon2_id).map(|v| v.len()), Some(3));

    // Verify limit works
    let limited = storage.get_beacon_locations_batch(&ids, Some(1)).await.expect("batch with limit should succeed");

    assert_eq!(limited.get(&beacon1_id).map(|v| v.len()), Some(1));
    assert_eq!(limited.get(&beacon2_id).map(|v| v.len()), Some(1));

    // Empty input returns empty map
    let empty = storage.get_beacon_locations_batch(&[], Some(10)).await.expect("empty batch should succeed");

    assert!(empty.is_empty());
}

#[tokio::test]
async fn test_create_beacon_info_zero_timeout_no_expiry() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));
    let room_id = unique_room_id();
    let event_id = unique_event_id();

    let created = storage
        .create_beacon_info(CreateBeaconInfoParams {
            room_id: room_id.clone(),
            event_id: event_id.clone(),
            state_key: "@forever:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            description: None,
            timeout: 0,
            is_live: true,
            asset_type: "m.self".to_string(),
            created_ts: 1700000000000,
        })
        .await
        .expect("create with timeout=0 should succeed");

    assert_eq!(created.timeout, 0);
    assert!(created.expires_at.is_none(), "expires_at should be None when timeout is 0");
}

#[tokio::test]
async fn test_update_beacon_info_nonexistent_returns_none() {
    let (_isolated, pool) = test_pool().await;
    let storage = BeaconStorage::new(Arc::clone(&pool));

    let result =
        storage.update_beacon_info("!nonexistent", "$nonexistent", false, None).await.expect("query should succeed");

    assert!(result.is_none(), "updating nonexistent beacon should return None");
}
