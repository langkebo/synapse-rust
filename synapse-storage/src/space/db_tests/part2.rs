//! Space DB tests, part 2 (split from `db_tests.rs` for the file-size ratchet).

use super::*;

#[tokio::test]
async fn test_search_spaces_empty_query_returns_empty() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");

    let results = storage.search_spaces("", 10, None).await.expect("search_spaces should succeed");
    assert!(results.is_empty(), "empty query should return empty vec");

    let results = storage.search_spaces("   ", 10, None).await.expect("search_spaces should succeed");
    assert!(results.is_empty(), "whitespace-only query should return empty vec");
}

// === Test 18: search_spaces (anonymous finds public spaces only) ===
#[tokio::test]
async fn test_search_spaces_anonymous_finds_public() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_search_pub_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("SearchablePublicSpace".to_string()),
        topic: Some("PublicTopicKeyword".to_string()),
        avatar_url: None,
        creator: "@sp:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: Some(true),
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Anonymous search should find the public space
    let results =
        storage.search_spaces("SearchablePublicSpace", 10, None).await.expect("anonymous search should succeed");
    assert!(results.iter().any(|s| s.space_id == space.space_id), "should find public space");

    // Also search by topic keyword
    let results_topic =
        storage.search_spaces("PublicTopicKeyword", 10, None).await.expect("topic search should succeed");
    assert!(results_topic.iter().any(|s| s.space_id == space.space_id), "should find by topic");

    cleanup(&pool, &space.space_id).await;
}

// === Test 19: search_spaces (with user finds private spaces) ===
#[tokio::test]
async fn test_search_spaces_with_user_excludes_private() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_search_priv_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("PrivateKeywordSpace".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@priv_owner:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: Some(false),
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Anonymous search should NOT find the private space
    let anon_results =
        storage.search_spaces("PrivateKeywordSpace", 10, None).await.expect("anonymous search should succeed");
    assert!(!anon_results.iter().any(|s| s.space_id == space.space_id), "anonymous should not find private space");

    // Logged-in discovery search must also exclude private spaces
    let owner_results = storage
        .search_spaces("PrivateKeywordSpace", 10, Some("@priv_owner:example.com"))
        .await
        .expect("owner search should succeed");
    assert!(
        !owner_results.iter().any(|s| s.space_id == space.space_id),
        "discovery search must not expose private space to any user"
    );

    cleanup(&pool, &space.space_id).await;
}

// === Test 20: get_space_statistics ===
#[tokio::test]
async fn test_get_space_statistics_returns_rows() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_stat_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Statistics Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@stat:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: Some(true),
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Insert a statistics row directly
    let now = current_timestamp_millis();
    let _ = sqlx::query(
            r"INSERT INTO space_statistics (space_id, name, is_public, child_room_count, member_count, created_ts, updated_ts)
               VALUES ($1, $2, TRUE, 2, 5, $3, $3)
               ON CONFLICT (space_id) DO UPDATE SET member_count = 5, child_room_count = 2",
        )
        .bind(&space.space_id)
        .bind("Statistics Space")
        .bind(now)
        .execute(&*pool)
        .await
        .unwrap();

    let stats = storage.get_space_statistics(10).await.expect("get_space_statistics should succeed");
    assert!(stats.iter().any(|s| s.get("space_id").and_then(|v| v.as_str()) == Some(space.space_id.as_str())));

    // Clean up the statistics row
    let _ =
        sqlx::query(r"DELETE FROM space_statistics WHERE space_id = $1").bind(&space.space_id).execute(&*pool).await;
    cleanup(&pool, &space.space_id).await;
}

// === Test 21: get_recursive_hierarchy (flat, no children) ===
#[tokio::test]
async fn test_get_recursive_hierarchy_flat() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_rec_flat_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Recursive Flat".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@rf:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // No children added, so recursive hierarchy should be empty
    let children = storage
        .get_recursive_hierarchy(&space.space_id, 3, false)
        .await
        .expect("get_recursive_hierarchy should succeed");
    assert!(children.is_empty(), "space with no children should return empty hierarchy");

    cleanup(&pool, &space.space_id).await;
}

// === Test 22: get_recursive_hierarchy (with children) ===
#[tokio::test]
async fn test_get_recursive_hierarchy_with_children() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_rec_parent_{}:example.com", uuid::Uuid::new_v4());
    let child_room_id = format!("!rec_child_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Recursive Parent".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@rp:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    storage
        .add_child(AddChildRequest {
            space_id: space.space_id.clone(),
            room_id: child_room_id.clone(),
            sender: "@rp:example.com".to_string(),
            is_suggested: false,
            via_servers: vec!["example.com".to_string()],
        })
        .await
        .unwrap();

    let children = storage
        .get_recursive_hierarchy(&space.space_id, 3, false)
        .await
        .expect("get_recursive_hierarchy should succeed");
    assert_eq!(children.len(), 1, "should find one child");
    assert_eq!(children[0].room_id, child_room_id);
    assert_eq!(children[0].depth, 0);

    // suggested_only=true should still return non-suggested children (filter happens at deeper levels)
    let suggested_children = storage
        .get_recursive_hierarchy(&space.space_id, 3, true)
        .await
        .expect("get_recursive_hierarchy with suggested_only should succeed");
    // The child we added is not suggested, so it should be excluded when suggested_only=true
    // (the collect_hierarchy_recursive filters non-suggested at depth > 0, but depth 0 children
    // are included regardless; verify the behavior is consistent)
    let _ = suggested_children; // just verify it doesn't error

    cleanup(&pool, &space.space_id).await;
}

// === Test 22b: get_recursive_hierarchy(suggested_only = true) decodes the JSONB column ===
//
// D-09: the `suggested_only` branch selected `via_servers` straight into `Vec<String>`, but
// the column is JSONB, so any row it actually returned failed with `ColumnDecode`. The old
// fixture set `is_suggested = FALSE` on every child, so `WHERE is_suggested = TRUE` matched
// nothing and the decode path was never exercised.
#[tokio::test]
async fn test_recursive_hierarchy_suggested_only_decodes_jsonb_via_servers() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_sugg_{}:example.com", uuid::Uuid::new_v4());
    let suggested_room = format!("!sugg_yes_{}:example.com", uuid::Uuid::new_v4());
    let plain_room = format!("!sugg_no_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Suggested Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@sugg:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    storage
        .add_child(AddChildRequest {
            space_id: space.space_id.clone(),
            room_id: suggested_room.clone(),
            sender: "@sugg:example.com".to_string(),
            is_suggested: true,
            via_servers: vec!["a.example".to_string(), "b.example".to_string()],
        })
        .await
        .unwrap();
    storage
        .add_child(AddChildRequest {
            space_id: space.space_id.clone(),
            room_id: plain_room.clone(),
            sender: "@sugg:example.com".to_string(),
            is_suggested: false,
            via_servers: vec!["c.example".to_string()],
        })
        .await
        .unwrap();

    let suggested = storage
        .get_recursive_hierarchy(&space.space_id, 3, true)
        .await
        .expect("suggested_only hierarchy must decode the JSONB via_servers column");

    assert_eq!(suggested.len(), 1, "only the suggested child belongs in this view");
    assert_eq!(suggested[0].room_id, suggested_room);
    assert_eq!(
        suggested[0].via_servers,
        vec!["a.example".to_string(), "b.example".to_string()],
        "the JSONB array must round-trip element-wise and in order"
    );

    cleanup(&pool, &space.space_id).await;
}

// === Test 23: get_space_hierarchy_paginated (no children) ===
#[tokio::test]
async fn test_get_space_hierarchy_paginated_no_children() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_pag_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Paginated Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@pg:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    let response = storage
        .get_space_hierarchy_paginated(&space.space_id, 3, false, Some(10), None, None)
        .await
        .expect("get_space_hierarchy_paginated should succeed");
    assert!(response.rooms.is_empty(), "no children means no rooms in hierarchy");
    assert!(response.next_batch.is_none());

    cleanup(&pool, &space.space_id).await;
}

// === Test 24: get_space_hierarchy_paginated (with from cursor) ===
#[tokio::test]
async fn test_get_space_hierarchy_paginated_with_from() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_pag_from_{}:example.com", uuid::Uuid::new_v4());
    let child_room_1 = format!("!pag_child1_{}:example.com", uuid::Uuid::new_v4());
    let child_room_2 = format!("!pag_child2_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Paginated From Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@pf:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Add two child rooms (non-space children, so build_hierarchy_room returns a default room).
    // The hierarchy filters children by visibility, so give them public `rooms` rows.
    for child_room in [&child_room_1, &child_room_2] {
        sqlx::query("INSERT INTO rooms (room_id, created_ts, is_public) VALUES ($1, 0, TRUE) ON CONFLICT DO NOTHING")
            .bind(child_room)
            .execute(&*pool)
            .await
            .unwrap();
        storage
            .add_child(AddChildRequest {
                space_id: space.space_id.clone(),
                room_id: child_room.clone(),
                sender: "@pf:example.com".to_string(),
                is_suggested: false,
                via_servers: vec!["example.com".to_string()],
            })
            .await
            .unwrap();
    }

    // First page with limit=1
    let response = storage
        .get_space_hierarchy_paginated(&space.space_id, 3, false, Some(1), None, Some("@pf:example.com"))
        .await
        .expect("first page should succeed");
    assert_eq!(response.rooms.len(), 1, "first page should have 1 room");

    // If there's a next_batch, fetch the second page using it as the from cursor
    if let Some(next) = response.next_batch {
        let response2 = storage
            .get_space_hierarchy_paginated(&space.space_id, 3, false, Some(1), Some(&next), Some("@pf:example.com"))
            .await
            .expect("second page should succeed");
        assert!(
            !response2.rooms.is_empty() || response2.next_batch.is_none(),
            "second page should have content or end"
        );
    }

    cleanup(&pool, &space.space_id).await;
}

// === Test 25: check_user_can_see_space (public space) ===
#[tokio::test]
async fn test_check_user_can_see_space_public() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_see_pub_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("See Public".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@see:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: Some(true),
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Anyone can see a public space
    let can_see =
        storage.check_user_can_see_space(&space.space_id, "@anyone:example.com").await.expect("check should succeed");
    assert!(can_see, "any user should be able to see a public space");

    cleanup(&pool, &space.space_id).await;
}

// === Test 26: check_user_can_see_space (private, member) ===
#[tokio::test]
async fn test_check_user_can_see_space_private_member() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_see_priv_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("See Private".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@priv_creator:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: Some(false),
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Creator is a member, should be able to see
    let can_see_creator = storage
        .check_user_can_see_space(&space.space_id, "@priv_creator:example.com")
        .await
        .expect("check creator should succeed");
    assert!(can_see_creator, "creator (member) should see private space");

    // Add another member, they should be able to see
    storage.add_space_member(&space.space_id, "@member:example.com", "join", None).await.unwrap();
    let can_see_member = storage
        .check_user_can_see_space(&space.space_id, "@member:example.com")
        .await
        .expect("check member should succeed");
    assert!(can_see_member, "member should see private space");

    cleanup(&pool, &space.space_id).await;
}

// === Test 27: check_user_can_see_space (private, non-member) ===
#[tokio::test]
async fn test_check_user_can_see_space_private_non_member() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_see_nonmem_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("See NonMember".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@nm_creator:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: Some(false),
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Non-member should NOT be able to see
    let can_see = storage
        .check_user_can_see_space(&space.space_id, "@stranger:example.com")
        .await
        .expect("check non-member should succeed");
    assert!(!can_see, "non-member should not see private space");

    cleanup(&pool, &space.space_id).await;
}

// === Test 28: check_user_can_see_space (nonexistent returns false) ===
#[tokio::test]
async fn test_check_user_can_see_space_nonexistent() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");

    let can_see = storage
        .check_user_can_see_space("!nonexistent:example.com", "@user:example.com")
        .await
        .expect("check nonexistent should succeed");
    assert!(!can_see, "nonexistent space should return false");
}

// === Test 29: get_parent_spaces ===
#[tokio::test]
async fn test_get_parent_spaces() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let parent_room_id = format!("!sp_parent_{}:example.com", uuid::Uuid::new_v4());
    let child_room_id = format!("!sp_child_room_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: parent_room_id.clone(),
        name: Some("Parent Space".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@p:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let parent_space = storage.create_space(request).await.unwrap();

    // Add child_room_id as a child of parent_space
    storage
        .add_child(AddChildRequest {
            space_id: parent_space.space_id.clone(),
            room_id: child_room_id.clone(),
            sender: "@p:example.com".to_string(),
            is_suggested: false,
            via_servers: vec!["example.com".to_string()],
        })
        .await
        .unwrap();

    // get_parent_spaces(child_room_id) should return spaces that contain child_room_id as a child
    let parents = storage.get_parent_spaces(&child_room_id).await.expect("get_parent_spaces should succeed");
    assert!(!parents.is_empty(), "should find at least one parent");
    assert!(parents.iter().any(|p| p.space_id == parent_space.space_id), "should find the parent space");

    cleanup(&pool, &parent_space.space_id).await;
}

// === Test 30: get_space_tree_path (root space) ===
#[tokio::test]
async fn test_get_space_tree_path_root() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let room_id = format!("!sp_tree_root_{}:example.com", uuid::Uuid::new_v4());

    let request = CreateSpaceRequest {
        room_id: room_id.clone(),
        name: Some("Tree Root".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@tr:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let space = storage.create_space(request).await.unwrap();

    // Root space (no parent) should have a path of just itself
    let path = storage.get_space_tree_path(&space.space_id).await.expect("get_space_tree_path should succeed");
    assert_eq!(path.len(), 1, "root space path should contain only itself");
    assert_eq!(path[0].space_id, space.space_id);

    cleanup(&pool, &space.space_id).await;
}

// === Test 31: get_space_tree_path (nested space) ===
#[tokio::test]
async fn test_get_space_tree_path_nested() {
    let (_isolated, pool) = test_pool().await;
    let storage = SpaceStorage::new(&pool, "example.com");
    let parent_room_id = format!("!sp_tree_parent_{}:example.com", uuid::Uuid::new_v4());
    let child_room_id = format!("!sp_tree_child_{}:example.com", uuid::Uuid::new_v4());

    // Create parent space
    let parent_request = CreateSpaceRequest {
        room_id: parent_room_id.clone(),
        name: Some("Tree Parent".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@tp:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: None,
    };
    let parent_space = storage.create_space(parent_request).await.unwrap();

    // Create child space with parent_space_id pointing to parent
    let child_request = CreateSpaceRequest {
        room_id: child_room_id.clone(),
        name: Some("Tree Child".to_string()),
        topic: None,
        avatar_url: None,
        creator: "@tc:example.com".to_string(),
        join_rule: None,
        visibility: None,
        is_public: None,
        parent_space_id: Some(parent_space.space_id.clone()),
    };
    let child_space = storage.create_space(child_request).await.unwrap();

    // Path from child should be [parent, child]
    let path =
        storage.get_space_tree_path(&child_space.space_id).await.expect("get_space_tree_path nested should succeed");
    assert_eq!(path.len(), 2, "nested space path should have 2 entries");
    assert_eq!(path[0].space_id, parent_space.space_id, "first entry should be the root parent");
    assert_eq!(path[1].space_id, child_space.space_id, "second entry should be the child");

    cleanup(&pool, &child_space.space_id).await;
    cleanup(&pool, &parent_space.space_id).await;
}

// === Test 32: resolve_space_id (by space_id) ===
