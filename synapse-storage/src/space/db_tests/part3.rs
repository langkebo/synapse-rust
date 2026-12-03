//! Space DB tests, part 3 (split from `db_tests.rs` for the file-size ratchet).

use super::*;

#[tokio::test]
async fn test_resolve_space_id_by_space_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_resolve_sid_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Resolve SID".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@rs:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Resolve by space_id
    let resolved = storage.resolve_space_id(&space.space_id).await.expect("resolve by space_id should succeed");
    assert_eq!(resolved, Some(space.space_id.clone()));

    cleanup(&pool, &space.space_id).await;
}

// === Test 33: resolve_space_id (by room_id) ===
#[tokio::test]
async fn test_resolve_space_id_by_room_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_resolve_rid_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Resolve RID".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@rr:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Resolve by room_id should return the space_id
    let resolved = storage.resolve_space_id(&room_id).await.expect("resolve by room_id should succeed");
    assert_eq!(resolved, Some(space.space_id.clone()));

    cleanup(&pool, &space.space_id).await;
}

// === Test 34: resolve_space_id (not found) ===
#[tokio::test]
async fn test_resolve_space_id_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");

    let resolved =
        storage.resolve_space_id("!nonexistent_resolve:example.com").await.expect("resolve nonexistent should succeed");
    assert!(resolved.is_none(), "nonexistent identifier should resolve to None");
}

// === Test 35: get_all_spaces_for_admin ===
#[tokio::test]
async fn test_get_all_spaces_for_admin() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_admin_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Admin Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@adm:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: Some(false), // private space, only admin listing should include it
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    let (all, _next_batch) =
        storage.get_all_spaces_for_admin(100, None).await.expect("get_all_spaces_for_admin should succeed");
    assert!(all.iter().any(|s| s.space_id == space.space_id), "admin listing should include the created space");

    cleanup(&pool, &space.space_id).await;
}

// === Test 36: get_space_by_identifier (by space_id) ===
#[tokio::test]
async fn test_get_space_by_identifier_by_space_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_ident_sid_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Ident SID".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@is:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    let found = storage
        .get_space_by_identifier(&space.space_id)
        .await
        .expect("get_space_by_identifier by space_id should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().space_id, space.space_id);

    cleanup(&pool, &space.space_id).await;
}

// === Test 37: get_space_by_identifier (by room_id) ===
#[tokio::test]
async fn test_get_space_by_identifier_by_room_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_ident_rid_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Ident RID".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@ir:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    let found =
        storage.get_space_by_identifier(&room_id).await.expect("get_space_by_identifier by room_id should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().space_id, space.space_id);

    cleanup(&pool, &space.space_id).await;
}

// === Test 38: get_space_by_identifier (not found) ===
#[tokio::test]
async fn test_get_space_by_identifier_not_found() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");

    let found = storage
        .get_space_by_identifier("!nonexistent_ident:example.com")
        .await
        .expect("get_space_by_identifier nonexistent should succeed");
    assert!(found.is_none());
}

// === Test 39: get_space_user_ids ===
#[tokio::test]
async fn test_get_space_user_ids() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_uids_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("User IDs Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@uids_creator:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Add another member
    storage.add_space_member(&space.space_id, "@uids_other:example.com", "join", None).await.unwrap();

    let (user_ids, _next_batch) =
        storage.get_space_user_ids(&space.space_id, 100, None).await.expect("get_space_user_ids should succeed");
    assert!(user_ids.contains(&"@uids_creator:example.com".to_string()), "should contain creator");
    assert!(user_ids.contains(&"@uids_other:example.com".to_string()), "should contain added member");

    cleanup(&pool, &space.space_id).await;
}

// === Test 40: get_space_room_ids ===
#[tokio::test]
async fn test_get_space_room_ids() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_rids_{}:example.com", uuid::Uuid::new_v4());
    let child_room_1 = format!("!rids_child1_{}:example.com", uuid::Uuid::new_v4());
    let child_room_2 = format!("!rids_child2_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Room IDs Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@rids:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    for child_room in [&child_room_1, &child_room_2] {
        storage
            .add_child(AddChildRequest {
                space_id: space.space_id.clone(),
                room_id: child_room.clone(),
                sender: "@rids:example.com".to_string(),
                is_suggested: false,
                via_servers: vec!["example.com".to_string()],
            })
            .await
            .unwrap();
    }

    let (room_ids, _next_batch) =
        storage.get_space_room_ids(&space.space_id, 100, None).await.expect("get_space_room_ids should succeed");
    assert!(room_ids.contains(&child_room_1), "should contain child room 1");
    assert!(room_ids.contains(&child_room_2), "should contain child room 2");

    cleanup(&pool, &space.space_id).await;
}

// === Test 41: delete_space_returning_count ===
#[tokio::test]
async fn test_delete_space_returning_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_delcnt_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Delete Count".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@dc:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    let count = storage
        .delete_space_returning_count(&space.space_id)
        .await
        .expect("delete_space_returning_count should succeed");
    assert_eq!(count, 1, "should delete exactly 1 row");

    // Verify it's gone
    let found = storage.get_space(&space.space_id).await.unwrap();
    assert!(found.is_none());

    cleanup(&pool, &space.space_id).await;
}

// === Test 42: delete_space_returning_count (nonexistent returns 0) ===
#[tokio::test]
async fn test_delete_space_returning_count_nonexistent() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");

    let count = storage
        .delete_space_returning_count("!nonexistent_delcnt:example.com")
        .await
        .expect("delete nonexistent should succeed");
    assert_eq!(count, 0, "should delete 0 rows for nonexistent space");
}

// === Test 43: get_space_children_paginated (no cursor) ===
#[tokio::test]
async fn test_get_space_children_paginated_no_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_childpag_{}:example.com", uuid::Uuid::new_v4());
    let child_room_1 = format!("!childpag1_{}:example.com", uuid::Uuid::new_v4());
    let child_room_2 = format!("!childpag2_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Children Paginated".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@cp:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    for child_room in [&child_room_1, &child_room_2] {
        storage
            .add_child(AddChildRequest {
                space_id: space.space_id.clone(),
                room_id: child_room.clone(),
                sender: "@cp:example.com".to_string(),
                is_suggested: false,
                via_servers: vec!["example.com".to_string()],
            })
            .await
            .unwrap();
    }

    // Get all children with a high limit
    let children = storage
        .get_space_children_paginated(&space.space_id, 10, None, None)
        .await
        .expect("get_space_children_paginated no cursor should succeed");
    assert_eq!(children.len(), 2, "should return both children");

    // Get with limit=1, should return only 1
    let limited = storage
        .get_space_children_paginated(&space.space_id, 1, None, None)
        .await
        .expect("get_space_children_paginated limit=1 should succeed");
    assert_eq!(limited.len(), 1, "should return only 1 child with limit=1");

    cleanup(&pool, &space.space_id).await;
}

// === Test 44: get_space_children_paginated (with cursor) ===
#[tokio::test]
async fn test_get_space_children_paginated_with_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_childcur_{}:example.com", uuid::Uuid::new_v4());
    let child_room_1 = format!("!childcur1_{}:example.com", uuid::Uuid::new_v4());
    let child_room_2 = format!("!childcur2_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Children Cursor".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@cc:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    for child_room in [&child_room_1, &child_room_2] {
        storage
            .add_child(AddChildRequest {
                space_id: space.space_id.clone(),
                room_id: child_room.clone(),
                sender: "@cc:example.com".to_string(),
                is_suggested: false,
                via_servers: vec!["example.com".to_string()],
            })
            .await
            .unwrap();
    }

    // First page: limit=1, no cursor
    let first_page =
        storage.get_space_children_paginated(&space.space_id, 1, None, None).await.expect("first page should succeed");
    assert_eq!(first_page.len(), 1);
    let first_child = &first_page[0];

    // Second page: use the first child's added_ts and id as cursor
    let second_page = storage
        .get_space_children_paginated(&space.space_id, 10, Some(first_child.added_ts), Some(first_child.id))
        .await
        .expect("second page with cursor should succeed");
    assert_eq!(second_page.len(), 1, "should return the remaining child");
    assert_ne!(second_page[0].id, first_child.id, "second page should not include the first child again");

    cleanup(&pool, &space.space_id).await;
}

// === Test 45: get_space_members_paginated (no cursor) ===
#[tokio::test]
async fn test_get_space_members_paginated_no_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_mempag_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Members Paginated".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@mp_creator:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Add another member
    storage.add_space_member(&space.space_id, "@mp_member:example.com", "join", None).await.unwrap();

    let members = storage
        .get_space_members_paginated(&space.space_id, 10, None, None)
        .await
        .expect("get_space_members_paginated no cursor should succeed");
    assert_eq!(members.len(), 2, "should return both members (creator + added)");

    // Limit=1 should return only 1
    let limited = storage
        .get_space_members_paginated(&space.space_id, 1, None, None)
        .await
        .expect("get_space_members_paginated limit=1 should succeed");
    assert_eq!(limited.len(), 1, "should return only 1 member with limit=1");

    cleanup(&pool, &space.space_id).await;
}

// === Test 46: get_space_members_paginated (with cursor) ===
#[tokio::test]
async fn test_get_space_members_paginated_with_cursor() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_memcur_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Members Cursor".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@mc_creator:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Add another member
    storage.add_space_member(&space.space_id, "@mc_member:example.com", "join", None).await.unwrap();

    // First page: limit=1, no cursor
    let first_page =
        storage.get_space_members_paginated(&space.space_id, 1, None, None).await.expect("first page should succeed");
    assert_eq!(first_page.len(), 1);
    let first_member = &first_page[0];

    // Second page: use first member's joined_ts and user_id as cursor
    let second_page = storage
        .get_space_members_paginated(&space.space_id, 10, Some(first_member.joined_ts), Some(&first_member.user_id))
        .await
        .expect("second page with cursor should succeed");
    assert_eq!(second_page.len(), 1, "should return the remaining member");
    assert_ne!(second_page[0].user_id, first_member.user_id, "second page should not include the first member again");

    cleanup(&pool, &space.space_id).await;
}
