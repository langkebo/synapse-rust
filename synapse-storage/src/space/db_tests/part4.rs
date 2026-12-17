//! Space DB tests, part 4 (split from `db_tests/mod.rs` for the file-size ratchet).

use super::*;

// === Test 14: get_space_hierarchy ===
#[tokio::test]
pub(super) async fn test_get_space_hierarchy() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_hier_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Hierarchy Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@h:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    let hierarchy = storage.get_space_hierarchy(&space.space_id, 2, 100).await.expect("hierarchy should succeed");
    // SpaceHierarchy has: space, children, members
    assert_eq!(hierarchy.space.space_id, space.space_id);
    assert!(!hierarchy.members.is_empty(), "creator should be a member");

    // Test with non-existent space_id
    let result = storage.get_space_hierarchy("!nonexistent:example.com", 2, 100).await;
    assert!(result.is_err(), "should error for non-existent space");

    cleanup(&pool, &space.space_id).await;
}

// === Test 15: add_space_event and get_space_events ===
#[tokio::test]
pub(super) async fn test_add_and_get_space_events() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_evt_{}:example.com", uuid::Uuid::new_v4());
    let event_id = format!("$evt_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Event Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@e:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Add a space event
    let added = storage
        .add_space_event(
            &event_id,
            &space.space_id,
            "m.space.child",
            "@sender:example.com",
            serde_json::json!({"via": ["example.com"]}),
            Some("!child:example.com"),
        )
        .await
        .expect("add_space_event should succeed");
    assert_eq!(added.event_id, event_id);
    assert_eq!(added.event_type, "m.space.child");

    // Get all events for the space
    let events = storage.get_space_events(&space.space_id, None, 10).await.expect("get_space_events should succeed");
    assert!(!events.is_empty());
    assert_eq!(events[0].event_id, event_id);

    // Get events filtered by type
    let filtered = storage
        .get_space_events(&space.space_id, Some("m.space.child"), 10)
        .await
        .expect("get_space_events filtered should succeed");
    assert!(!filtered.is_empty());

    // Get events filtered by non-matching type
    let no_match = storage
        .get_space_events(&space.space_id, Some("m.room.create"), 10)
        .await
        .expect("get_space_events should succeed");
    assert!(no_match.is_empty());

    cleanup(&pool, &space.space_id).await;
}

// === Test 16: get_space_member_and_child_count ===
#[tokio::test]
pub(super) async fn test_get_space_member_and_child_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_count_{}:example.com", uuid::Uuid::new_v4());
    let child_room_id = format!("!child_count_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Count Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@cnt:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Initially: 1 member (creator), 0 children
    let (member_count, child_count) = storage
        .get_space_member_and_child_count(&space.space_id)
        .await
        .expect("get_space_member_and_child_count should succeed");
    assert_eq!(member_count, 1);
    assert_eq!(child_count, 0);

    // Add a child
    storage
        .add_child(AddChildRequest {
            space_id: space.space_id.clone(),
            room_id: child_room_id.clone(),
            sender: "@sender:example.com".to_string(),
            is_suggested: false,
            via_servers: vec!["example.com".to_string()],
        })
        .await
        .unwrap();

    // Add another member
    storage.add_space_member(&space.space_id, "@other:example.com", "join", None).await.unwrap();

    let (member_count2, child_count2) =
        storage.get_space_member_and_child_count(&space.space_id).await.expect("count should succeed after adding");
    assert_eq!(member_count2, 2);
    assert_eq!(child_count2, 1);

    cleanup(&pool, &space.space_id).await;
}

// === Test 17: m.space.child event projection keeps the index in sync ===
#[tokio::test]
pub(super) async fn test_project_space_child_event_upserts_and_deletes_index_row() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_proj_{}:example.com", uuid::Uuid::new_v4());
    let child_room_id = format!("!child_proj_{}:example.com", uuid::Uuid::new_v4());
    let space = storage
        .create_space(CreateSpaceRequest {
            room_id,
            name: Some("Projection Space".to_string()),
            topic: None,
            avatar_url: None,
            creator: "@proj:example.com".to_string(),
            join_rule: None,
            visibility: None,
            is_public: None,
            parent_space_id: None,
        })
        .await
        .unwrap();

    storage
        .project_space_child_event(
            &space.room_id,
            &child_room_id,
            "@proj:example.com",
            &serde_json::json!({"via": ["example.com"], "suggested": true}),
            1234,
        )
        .await
        .expect("project add should succeed");
    let children = storage.get_space_children(&space.space_id).await.unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].room_id, child_room_id);
    assert_eq!(children[0].via_servers, vec!["example.com".to_string()]);
    assert!(children[0].is_suggested);
    assert_eq!(children[0].added_ts, 1234);

    // Empty `via` is the spec removal marker and must delete the index row.
    storage
        .project_space_child_event(&space.room_id, &child_room_id, "@proj:example.com", &serde_json::json!({}), 5678)
        .await
        .expect("project remove should succeed");
    assert!(storage.get_space_children(&space.space_id).await.unwrap().is_empty());

    cleanup(&pool, &space.space_id).await;
}

// === Test 18: tx variants roll back together ===
#[tokio::test]
pub(super) async fn test_add_child_tx_rolls_back_on_drop() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_tx_{}:example.com", uuid::Uuid::new_v4());
    let child_room_id = format!("!child_tx_{}:example.com", uuid::Uuid::new_v4());
    let space = storage
        .create_space(CreateSpaceRequest {
            room_id,
            name: Some("Tx Space".to_string()),
            topic: None,
            avatar_url: None,
            creator: "@tx:example.com".to_string(),
            join_rule: None,
            visibility: None,
            is_public: None,
            parent_space_id: None,
        })
        .await
        .unwrap();

    let mut tx = storage.begin().await.expect("begin tx");
    storage
        .add_child_tx(
            &mut tx,
            AddChildRequest {
                space_id: space.space_id.clone(),
                room_id: child_room_id,
                sender: "@tx:example.com".to_string(),
                is_suggested: false,
                via_servers: vec!["example.com".to_string()],
            },
        )
        .await
        .expect("add_child_tx");
    tx.rollback().await.expect("rollback");
    assert!(storage.get_space_children(&space.space_id).await.unwrap().is_empty());

    cleanup(&pool, &space.space_id).await;
}
