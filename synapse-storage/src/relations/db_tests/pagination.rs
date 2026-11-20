use super::*;

// --- get_relations ---

#[tokio::test]
async fn test_get_relations_forward_pagination() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    // Insert 5 relations with staggered timestamps
    let mut event_ids = Vec::new();
    for i in 0..5 {
        let event_id = format!("$event_{suffix}_{i}:localhost");
        event_ids.push(event_id.clone());
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id,
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.annotation".to_string(),
            sender: format!("@user_{i}_{suffix}:example.com"),
            origin_server_ts: 1000 + (i as i64) * 100,
            content: json!({"body": format!("{}", i)}),
        };
        storage.create_relation(params).await.unwrap();
    }

    let params = RelationQueryParams {
        room_id: format!("!room_{suffix}:example.com"),
        relates_to_event_id: relates_to.clone(),
        relation_type: None,
        event_type: None,
        limit: Some(10),
        from: None,
        direction: Some("f".to_string()),
        recurse: false,
    };

    let results = storage.get_relations(params).await.expect("get_relations forward should succeed");

    assert_eq!(results.len(), 5);
    // Forward: ORDER BY origin_server_ts ASC, event_id ASC
    assert!(results[0].origin_server_ts <= results[1].origin_server_ts);
    assert!(results[1].origin_server_ts <= results[2].origin_server_ts);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_get_relations_backward_pagination() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    for i in 0..5 {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$event_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.annotation".to_string(),
            sender: format!("@user_{i}_{suffix}:example.com"),
            origin_server_ts: 1000 + (i as i64) * 100,
            content: json!({"body": format!("{}", i)}),
        };
        storage.create_relation(params).await.unwrap();
    }

    let params = RelationQueryParams {
        room_id: format!("!room_{suffix}:example.com"),
        relates_to_event_id: relates_to.clone(),
        relation_type: None,
        event_type: None,
        limit: Some(10),
        from: None,
        direction: Some("b".to_string()),
        recurse: false,
    };

    let results = storage.get_relations(params).await.expect("get_relations backward should succeed");

    assert_eq!(results.len(), 5);
    // Backward: ORDER BY origin_server_ts DESC, event_id DESC
    assert!(results[0].origin_server_ts >= results[1].origin_server_ts);
    assert!(results[1].origin_server_ts >= results[2].origin_server_ts);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_get_relations_with_cursor() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    for i in 0..5 {
        let params = CreateRelationParams {
            room_id: format!("!room_{suffix}:example.com"),
            event_id: format!("$event_{suffix}_{i}:localhost"),
            relates_to_event_id: relates_to.clone(),
            relation_type: "m.annotation".to_string(),
            sender: format!("@user_{i}_{suffix}:example.com"),
            origin_server_ts: 1000 + (i as i64) * 100,
            content: json!({"body": format!("{}", i)}),
        };
        storage.create_relation(params).await.unwrap();
    }

    // Get first page (forward, first 2)
    let page1 = storage
        .get_relations(RelationQueryParams {
            room_id: format!("!room_{suffix}:example.com"),
            relates_to_event_id: relates_to.clone(),
            relation_type: None,
            event_type: None,
            limit: Some(2),
            from: None,
            direction: Some("f".to_string()),
            recurse: false,
        })
        .await
        .expect("first page should succeed");

    assert_eq!(page1.len(), 2);

    // Get second page using keyset cursor (ts:event_id format)。
    // 行值比较 (origin_server_ts, event_id) > (ts, eid) 才能正确匹配 ORDER BY。
    let last = page1.last().unwrap();
    let cursor = encode_keyset_cursor(last.origin_server_ts, &last.event_id);
    let page2 = storage
        .get_relations(RelationQueryParams {
            room_id: format!("!room_{suffix}:example.com"),
            relates_to_event_id: relates_to.clone(),
            relation_type: None,
            event_type: None,
            limit: Some(10),
            from: Some(cursor),
            direction: Some("f".to_string()),
            recurse: false,
        })
        .await
        .expect("second page should succeed");

    // Should have the remaining 3 items
    assert_eq!(page2.len(), 3);
    // The first item of page2 should come after the last item of page1 (ASC order)
    assert!(page2[0].origin_server_ts >= page1.last().unwrap().origin_server_ts);

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}

#[tokio::test]
async fn test_get_relations_with_type_filter() {
    let (_isolated, pool) = test_pool().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;

    let storage = RelationsStorage::new(&pool);
    let relates_to = format!("$related_{suffix}:localhost");

    // Insert 2 annotations and 1 reference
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

    let annot_results = storage
        .get_relations(RelationQueryParams {
            room_id: format!("!room_{suffix}:example.com"),
            relates_to_event_id: relates_to.clone(),
            relation_type: Some("m.annotation".to_string()),
            event_type: None,
            limit: Some(10),
            from: None,
            direction: None,
            recurse: false,
        })
        .await
        .expect("get_relations with annotation filter should succeed");

    assert_eq!(annot_results.len(), 2);
    for r in &annot_results {
        assert_eq!(r.relation_type, "m.annotation");
    }

    cleanup_relations(&pool, &suffix).await;
    ensure_test_room(&pool, &format!("!room_{suffix}:example.com")).await;
}
