use super::*;

// 1. Registering the same event twice is idempotent and keeps the first TTL.
#[tokio::test]
async fn register_burn_event_is_idempotent_and_keeps_first_ttl() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let event_id = format!("$register_{suffix}");
    let room_id = format!("!register_{suffix}:test.com");

    storage
        .register_burn_event(&event_id, &room_id, "@register:test.com", 60_000)
        .await
        .expect("first register_burn_event should succeed");
    storage
        .register_burn_event(&event_id, &room_id, "@register:test.com", 120_000)
        .await
        .expect("second register_burn_event should succeed");

    let row = storage
        .get_burn_event(&event_id)
        .await
        .expect("get_burn_event should succeed")
        .expect("registered event must exist");

    assert_eq!(row.ttl_ms, 60_000);
    assert_eq!(row.state, "sent");
}

// 2. Media reference counting excludes the event being purged.
#[tokio::test]
async fn count_burn_media_refs_excludes_target_event() {
    let (_isolated, pool) = test_pool().await;
    let storage = BurnAfterReadStorage::new(&pool);
    let suffix = uuid::Uuid::new_v4();
    let event_id = format!("$media_a_{suffix}");
    let other_event_id = format!("$media_b_{suffix}");
    let url = format!("mxc://test/{suffix}");

    storage
        .add_burn_media(&event_id, &url, None, "@media:test.com")
        .await
        .expect("add_burn_media for target event should succeed");
    storage
        .add_burn_media(&other_event_id, &url, None, "@media:test.com")
        .await
        .expect("add_burn_media for other event should succeed");

    let refs = storage.count_burn_media_refs(&url, &event_id).await.expect("count_burn_media_refs should succeed");

    assert_eq!(refs, 1);
}
