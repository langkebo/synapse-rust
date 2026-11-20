use super::*;

// --- create_relation ---

#[tokio::test]
async fn test_create_relation_returns_valid_record() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let params = make_params(&suffix);

    let rel = storage.create_relation(params).await.expect("create_relation should succeed");

    assert!(rel.id > 0);
    assert_eq!(rel.room_id, format!("!room_{suffix}:example.com"));
    assert_eq!(rel.event_id, format!("$event_{suffix}:localhost"));
    assert_eq!(rel.relates_to_event_id, format!("$related_{suffix}:localhost"));
    assert_eq!(rel.relation_type, "m.annotation");
    assert_eq!(rel.sender, format!("@user_{suffix}:example.com"));
    assert!(!rel.is_redacted);
    assert!(rel.created_ts > 0);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_create_relation_upsert_updates_existing() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);

    let params1 = make_params(&suffix);
    let rel1 = storage.create_relation(params1).await.expect("first create_relation should succeed");

    // Upsert with same (event_id, relation_type, sender) but different content
    let params2 = CreateRelationParams {
        room_id: format!("!room_{suffix}:example.com"),
        event_id: format!("$event_{suffix}:localhost"),
        relates_to_event_id: format!("$related_{suffix}:localhost"),
        relation_type: "m.annotation".to_string(),
        sender: format!("@user_{suffix}:example.com"),
        origin_server_ts: current_timestamp_millis() + 1000,
        content: json!({"body": "👎", "extra": true}),
    };

    let rel2 = storage.create_relation(params2).await.expect("upsert create_relation should succeed");

    // Same row id, but updated content and origin_server_ts
    assert_eq!(rel2.id, rel1.id);
    assert_eq!(rel2.content, json!({"body": "👎", "extra": true}));
    assert!(rel2.origin_server_ts > rel1.origin_server_ts);
    assert!(!rel2.is_redacted);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

// --- get_relation ---

#[tokio::test]
async fn test_get_relation_returns_existing() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let params = make_params(&suffix);
    let created = storage.create_relation(params).await.expect("create_relation should succeed");

    let found = storage
        .get_relation(&format!("!room_{suffix}:example.com"), &format!("$event_{suffix}:localhost"))
        .await
        .expect("get_relation should succeed");

    assert!(found.is_some());
    let found = found.unwrap();
    assert_eq!(found.id, created.id);
    assert_eq!(found.event_id, created.event_id);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_get_relation_returns_none_for_unknown() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);

    let result = storage
        .get_relation(&format!("!room_{suffix}:example.com"), "$nonexistent")
        .await
        .expect("get_relation should succeed");

    assert!(result.is_none());

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_get_relation_skips_redacted() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let params = make_params(&suffix);
    let _ = storage.create_relation(params).await.expect("create_relation should succeed");

    // Redact it
    storage
        .redact_relation(&format!("!room_{suffix}:example.com"), &format!("$event_{suffix}:localhost"))
        .await
        .expect("redact_relation should succeed");

    // get_relation should skip redacted rows
    let result = storage
        .get_relation(&format!("!room_{suffix}:example.com"), &format!("$event_{suffix}:localhost"))
        .await
        .expect("get_relation should succeed");

    assert!(result.is_none());

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

// --- count_relations ---

#[tokio::test]
async fn test_count_relations_no_filter() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    // Insert 3 annotations for the same target
    for i in 0..3 {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$event_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.annotation".to_string(),
            sender: format!("@user_{i}_{suffix}:example.com"),
            origin_server_ts: current_timestamp_millis(),
            content: json!({"body": "👍"}),
        };
        storage.create_relation(params).await.expect("create_relation should succeed");
    }

    let count = storage
        .count_relations(&format!("!room_{suffix}:example.com"), &relates_to, None, None)
        .await
        .expect("count_relations should succeed");

    assert_eq!(count, 3);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_count_relations_with_type_filter() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    // Insert 2 annotations
    for i in 0..2 {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$annot_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.annotation".to_string(),
            sender: format!("@user_{i}_{suffix}:example.com"),
            origin_server_ts: current_timestamp_millis(),
            content: json!({"body": "👍"}),
        };
        storage.create_relation(params).await.unwrap();
    }

    // Insert 1 reference
    let ref_params = CreateRelationParams {
        room_id: format!("!room_{suffix}:example.com"),
        event_id: format!("$ref_{suffix}:localhost"),
        relates_to_event_id: relates_to.clone(),
        relation_type: "m.reference".to_string(),
        sender: format!("@user_ref_{suffix}:example.com"),
        origin_server_ts: current_timestamp_millis(),
        content: json!({"body": "ref"}),
    };
    storage.create_relation(ref_params).await.unwrap();

    let annot_count = storage
        .count_relations(&format!("!room_{suffix}:example.com"), &relates_to, Some("m.annotation"), None)
        .await
        .expect("count_relations with filter should succeed");

    assert_eq!(annot_count, 2);

    let ref_count = storage
        .count_relations(&format!("!room_{suffix}:example.com"), &relates_to, Some("m.reference"), None)
        .await
        .expect("count_relations with filter should succeed");

    assert_eq!(ref_count, 1);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}
