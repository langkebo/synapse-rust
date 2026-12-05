use super::*;

// --- get_annotations ---

#[tokio::test]
async fn test_get_annotations_returns_only_annotations() {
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

    // Insert 1 reference (should not appear in annotations)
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

    let annotations = storage
        .get_annotations(&format!("!room_{suffix}:example.com"), &relates_to, None)
        .await
        .expect("get_annotations should succeed");

    assert_eq!(annotations.len(), 2);
    for a in &annotations {
        assert_eq!(a.relation_type, "m.annotation");
    }

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_get_annotations_respects_limit() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    for i in 0..5 {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$annot_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.annotation".to_string(),
            sender: format!("@user_{i}_{suffix}:example.com"),
            origin_server_ts: current_timestamp_millis(),
            content: json!({"body": format!("{}", i)}),
        };
        storage.create_relation(params).await.unwrap();
    }

    let annotations = storage
        .get_annotations(&format!("!room_{suffix}:example.com"), &relates_to, Some(3))
        .await
        .expect("get_annotations should succeed");

    assert_eq!(annotations.len(), 3);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

// --- get_references ---

#[tokio::test]
async fn test_get_references_returns_only_references() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    // Insert 2 references
    for i in 0..2 {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$ref_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.reference".to_string(),
            sender: format!("@user_{i}_{suffix}:example.com"),
            origin_server_ts: current_timestamp_millis(),
            content: json!({"body": format!("ref {}", i)}),
        };
        storage.create_relation(params).await.unwrap();
    }

    // Insert 1 annotation (should not appear in references)
    let annot_params = CreateRelationParams {
        room_id: format!("!room_{suffix}:example.com"),
        event_id: format!("$annot_{suffix}:localhost"),
        relates_to_event_id: relates_to.clone(),
        relation_type: "m.annotation".to_string(),
        sender: format!("@user_annot_{suffix}:example.com"),
        origin_server_ts: current_timestamp_millis(),
        content: json!({"body": "👍"}),
    };
    storage.create_relation(annot_params).await.unwrap();

    let references = storage
        .get_references(&format!("!room_{suffix}:example.com"), &relates_to, None)
        .await
        .expect("get_references should succeed");

    assert_eq!(references.len(), 2);
    for r in &references {
        assert_eq!(r.relation_type, "m.reference");
    }

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

// --- get_replacement ---

#[tokio::test]
async fn test_get_replacement_returns_latest() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");
    let sender = format!("@user_{suffix}:example.com");

    // Insert two replacements (same sender, same target) with staggered timestamps
    for i in 0..2 {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$replace_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.replace".to_string(),
            sender: sender.clone(),
            origin_server_ts: 1000 + (i as i64) * 500,
            content: json!({"body": format!("v{}", i), "msgtype": "m.text"}),
        };
        storage.create_relation(params).await.unwrap();
    }

    let replacement = storage
        .get_replacement(&format!("!room_{suffix}:example.com"), &relates_to, &sender)
        .await
        .expect("get_replacement should succeed");

    assert!(replacement.is_some());
    let replacement = replacement.unwrap();
    assert_eq!(replacement.relation_type, "m.replace");
    assert_eq!(replacement.sender, sender);
    // Should return the latest one (highest origin_server_ts, due to ORDER BY DESC LIMIT 1)
    assert!(replacement.content["body"].as_str().unwrap().contains("v1"));

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_get_replacement_returns_none_for_different_sender() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    let params = CreateRelationParams {
        room_id: format!("!room_{suffix}:example.com"),
        event_id: format!("$replace_{suffix}:localhost"),
        relates_to_event_id: relates_to.clone(),
        relation_type: "m.replace".to_string(),
        sender: format!("@alice_{suffix}:example.com"),
        origin_server_ts: current_timestamp_millis(),
        content: json!({"body": "edit", "msgtype": "m.text"}),
    };
    storage.create_relation(params).await.unwrap();

    let replacement = storage
        .get_replacement(&format!("!room_{suffix}:example.com"), &relates_to, &format!("@bob_{suffix}:example.com"))
        .await
        .expect("get_replacement should succeed");

    assert!(replacement.is_none());

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

// --- aggregate_annotations ---

#[tokio::test]
async fn test_aggregate_annotations_groups_by_body() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    // Insert 3 thumbs up and 2 thumbs down
    for i in 0..3 {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$annot_up_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.annotation".to_string(),
            sender: format!("@user_up_{i}_{suffix}:example.com"),
            origin_server_ts: current_timestamp_millis(),
            content: json!({"body": "👍"}),
        };
        storage.create_relation(params).await.unwrap();
    }
    for i in 0..2 {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$annot_down_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.annotation".to_string(),
            sender: format!("@user_down_{i}_{suffix}:example.com"),
            origin_server_ts: current_timestamp_millis(),
            content: json!({"body": "👎"}),
        };
        storage.create_relation(params).await.unwrap();
    }

    let agg = storage
        .aggregate_annotations(&format!("!room_{suffix}:example.com"), &relates_to, 0, 1000)
        .await
        .expect("aggregate_annotations should succeed");

    assert_eq!(agg.len(), 2);

    // The one with count 3 should come first (ORDER BY count DESC)
    assert_eq!(agg[0].count, 3);
    assert_eq!(agg[1].count, 2);

    // Both should have m.annotation type
    for a in &agg {
        assert_eq!(a.relation_type, "m.annotation");
    }

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_aggregate_annotations_excludes_non_annotations() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    // Insert 1 annotation
    let annot_params = CreateRelationParams {
        room_id: format!("!room_{suffix}:example.com"),
        event_id: format!("$annot_{suffix}:localhost"),
        relates_to_event_id: relates_to.clone(),
        relation_type: "m.annotation".to_string(),
        sender: format!("@user_{suffix}:example.com"),
        origin_server_ts: current_timestamp_millis(),
        content: json!({"body": "👍"}),
    };
    storage.create_relation(annot_params).await.unwrap();

    // Insert 1 reference (should not appear in aggregation)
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

    let agg = storage
        .aggregate_annotations(&format!("!room_{suffix}:example.com"), &relates_to, 0, 1000)
        .await
        .expect("aggregate_annotations should succeed");

    // Only the annotation should be aggregated
    assert_eq!(agg.len(), 1);
    assert_eq!(agg[0].count, 1);
    assert_eq!(agg[0].relation_type, "m.annotation");

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

/// BUS-07：聚合是计数面，必须套用与未读数一致的 history-visibility 下界，
/// 否则调用方看不到的历史上的表情仍会被统计进结果。
#[tokio::test]
async fn test_aggregate_annotations_respects_visibility_floor() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    for (i, (body, ts)) in [("old", 100_i64), ("new", 200_i64)].into_iter().enumerate() {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$annot_ts_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.annotation".to_string(),
            sender: format!("@user_ts_{i}_{suffix}:example.com"),
            origin_server_ts: ts,
            content: json!({"body": body}),
        };
        storage.create_relation(params).await.unwrap();
    }

    let agg = storage
        .aggregate_annotations(&format!("!room_{suffix}:example.com"), &relates_to, 150, 1000)
        .await
        .expect("aggregate_annotations should succeed");

    assert_eq!(agg.len(), 1, "annotations below the visibility floor must be dropped");
    assert_eq!(agg[0].key.as_deref(), Some("new"));

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

/// BUS-07：不同 key 的数量必须有上限，避免大量不同表情把单次请求放大成无界结果。
#[tokio::test]
async fn test_aggregate_annotations_respects_key_limit() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    for i in 0..3 {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$annot_limit_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.annotation".to_string(),
            sender: format!("@user_limit_{i}_{suffix}:example.com"),
            origin_server_ts: current_timestamp_millis(),
            content: json!({"body": format!("key-{i}")}),
        };
        storage.create_relation(params).await.unwrap();
    }

    let agg = storage
        .aggregate_annotations(&format!("!room_{suffix}:example.com"), &relates_to, 0, 2)
        .await
        .expect("aggregate_annotations should succeed");

    assert_eq!(agg.len(), 2, "distinct annotation keys must be capped by the limit");

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}
