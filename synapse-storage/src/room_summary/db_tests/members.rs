//! 成员相关用例（add/update/remove/get members、批量写入）。

use super::*;

// ── add_member ──────────────────────────────────────────────────

#[tokio::test]
async fn test_add_member_creates_record() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_am_{suffix}:localhost");
    let user_id = format!("@rs_am_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();

    let member = storage
        .add_member(CreateSummaryMemberRequest {
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            display_name: Some("Alice".to_string()),
            avatar_url: Some("mxc://localhost/alice".to_string()),
            membership: "join".to_string(),
            is_hero: Some(true),
            last_active_ts: Some(1_700_000_000_000i64),
        })
        .await
        .unwrap();

    assert_eq!(member.room_id, room_id);
    assert_eq!(member.user_id, user_id);
    assert_eq!(member.display_name.as_deref(), Some("Alice"));
    assert_eq!(member.avatar_url.as_deref(), Some("mxc://localhost/alice"));
    assert_eq!(member.membership, "join");
    assert!(member.is_hero);

    // Verify member counts were refreshed
    let summary = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(summary.member_count, Some(1));
    assert_eq!(summary.joined_member_count, Some(1));
    assert_eq!(summary.invited_member_count, Some(0));

    cleanup_summary_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_add_member_duplicate_upserts() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_amd_{suffix}:localhost");
    let user_id = format!("@rs_amd_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();

    // First add (creates the record)
    let _m1 = storage
        .add_member(CreateSummaryMemberRequest {
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            display_name: Some("First".to_string()),
            avatar_url: None,
            membership: "join".to_string(),
            is_hero: Some(false),
            last_active_ts: None,
        })
        .await
        .unwrap();

    // Duplicate with different membership
    let m2 = storage
        .add_member(CreateSummaryMemberRequest {
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            display_name: Some("Second".to_string()),
            avatar_url: Some("mxc://localhost/second".to_string()),
            membership: "leave".to_string(),
            is_hero: None,
            last_active_ts: None,
        })
        .await
        .unwrap();

    // Should update membership and overwrite display_name (COALESCE prefers EXCLUDED when non-null)
    assert_eq!(m2.membership, "leave");
    assert_eq!(m2.display_name.as_deref(), Some("Second"));
    assert_eq!(m2.avatar_url.as_deref(), Some("mxc://localhost/second"));

    cleanup_summary_data(&pool, &suffix).await;
}

// ── add_members_batch ───────────────────────────────────────────

#[tokio::test]
async fn test_add_members_batch_inserts_multiple() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_amb_{suffix}:localhost");
    let u1 = format!("@rs_amb1_{suffix}:localhost");
    let u2 = format!("@rs_amb2_{suffix}:localhost");
    let u3 = format!("@rs_amb3_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &u1).await;
    ensure_test_user(&pool, &u2).await;
    ensure_test_user(&pool, &u3).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();

    let affected = storage
        .add_members_batch(
            &room_id,
            vec![
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u1.clone(),
                    display_name: Some("User1".to_string()),
                    avatar_url: None,
                    membership: "join".to_string(),
                    is_hero: Some(true),
                    last_active_ts: None,
                },
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u2.clone(),
                    display_name: Some("User2".to_string()),
                    avatar_url: None,
                    membership: "join".to_string(),
                    is_hero: Some(false),
                    last_active_ts: None,
                },
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u3.clone(),
                    display_name: Some("User3".to_string()),
                    avatar_url: None,
                    membership: "invite".to_string(),
                    is_hero: None,
                    last_active_ts: None,
                },
            ],
        )
        .await
        .unwrap();

    assert_eq!(affected, 3);

    let members = storage.get_members(&room_id).await.unwrap();
    assert_eq!(members.len(), 3);

    // Member counts should be refreshed
    let summary = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(summary.member_count, Some(3));
    assert_eq!(summary.joined_member_count, Some(2));
    assert_eq!(summary.invited_member_count, Some(1));

    cleanup_summary_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_add_members_batch_empty_returns_zero() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_ambe_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;

    let storage = RoomSummaryStorage::new(&pool);
    let affected = storage.add_members_batch(&room_id, vec![]).await.unwrap();
    assert_eq!(affected, 0);

    cleanup_summary_data(&pool, &suffix).await;
}

// ── update_member ───────────────────────────────────────────────

#[tokio::test]
async fn test_update_member_changes_fields() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_um_{suffix}:localhost");
    let user_id = format!("@rs_um_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();
    storage
        .add_member(CreateSummaryMemberRequest {
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            display_name: Some("Original".to_string()),
            avatar_url: None,
            membership: "join".to_string(),
            is_hero: Some(false),
            last_active_ts: None,
        })
        .await
        .unwrap();

    let updated = storage
        .update_member(
            &room_id,
            &user_id,
            UpdateSummaryMemberRequest {
                display_name: Some("Updated".to_string()),
                avatar_url: Some("mxc://localhost/new_avatar".to_string()),
                membership: Some("leave".to_string()),
                is_hero: Some(true),
                last_active_ts: Some(1_700_000_000_000i64),
            },
        )
        .await
        .unwrap();

    assert_eq!(updated.display_name.as_deref(), Some("Updated"));
    assert_eq!(updated.avatar_url.as_deref(), Some("mxc://localhost/new_avatar"));
    assert_eq!(updated.membership, "leave");
    assert!(updated.is_hero);

    cleanup_summary_data(&pool, &suffix).await;
}

// ── remove_member ───────────────────────────────────────────────

#[tokio::test]
async fn test_remove_member_deletes_and_updates_counts() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_rm_{suffix}:localhost");
    let user_id = format!("@rs_rm_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();
    storage
        .add_member(CreateSummaryMemberRequest {
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            display_name: None,
            avatar_url: None,
            membership: "join".to_string(),
            is_hero: None,
            last_active_ts: None,
        })
        .await
        .unwrap();

    storage.remove_member(&room_id, &user_id).await.unwrap();

    let members = storage.get_members(&room_id).await.unwrap();
    assert!(members.is_empty());

    // Counts should be zero
    let summary = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(summary.member_count, Some(0));

    // Idempotent — removing again should not error
    storage.remove_member(&room_id, &user_id).await.unwrap();

    cleanup_summary_data(&pool, &suffix).await;
}

// ── get_members ─────────────────────────────────────────────────

#[tokio::test]
async fn test_get_members_returns_ordered_list() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_gm_{suffix}:localhost");
    let u1 = format!("@rs_gma_{suffix}:localhost");
    let u2 = format!("@rs_gmb_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &u1).await;
    ensure_test_user(&pool, &u2).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();

    storage
        .add_members_batch(
            &room_id,
            vec![
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u2.clone(),
                    display_name: None,
                    avatar_url: None,
                    membership: "join".to_string(),
                    is_hero: Some(false),
                    last_active_ts: None,
                },
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u1.clone(),
                    display_name: None,
                    avatar_url: None,
                    membership: "join".to_string(),
                    is_hero: Some(true),
                    last_active_ts: None,
                },
            ],
        )
        .await
        .unwrap();

    let members = storage.get_members(&room_id).await.unwrap();
    assert_eq!(members.len(), 2);
    // Heroes first, then by user_id
    assert!(members[0].is_hero);
    assert_eq!(members[0].user_id, u1);

    cleanup_summary_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_members_empty_room() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_gme_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();

    let members = storage.get_members(&room_id).await.unwrap();
    assert!(members.is_empty());

    cleanup_summary_data(&pool, &suffix).await;
}

// ── get_members_page（BE-02）────────────────────────────────────

#[tokio::test]
async fn test_get_members_page_applies_limit_and_offset() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_gmp_{suffix}:localhost");
    let u1 = format!("@rs_gmp1_{suffix}:localhost");
    let u2 = format!("@rs_gmp2_{suffix}:localhost");
    let u3 = format!("@rs_gmp3_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &u1).await;
    ensure_test_user(&pool, &u2).await;
    ensure_test_user(&pool, &u3).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: None,
        })
        .await
        .unwrap();

    storage
        .add_members_batch(
            &room_id,
            vec![
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u1.clone(),
                    display_name: None,
                    avatar_url: None,
                    membership: "join".to_string(),
                    is_hero: Some(false),
                    last_active_ts: None,
                },
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u2.clone(),
                    display_name: None,
                    avatar_url: None,
                    membership: "join".to_string(),
                    is_hero: Some(true),
                    last_active_ts: None,
                },
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u3.clone(),
                    display_name: None,
                    avatar_url: None,
                    membership: "join".to_string(),
                    is_hero: Some(false),
                    last_active_ts: None,
                },
            ],
        )
        .await
        .unwrap();

    // 排序为 `is_hero DESC, user_id`：u2（hero）→ u1 → u3。
    // 第一页只取 2 条：修复前该查询无 LIMIT，会返回全部 3 条。
    let first_page = storage.get_members_page(&room_id, 2, 0).await.unwrap();
    assert_eq!(first_page.iter().map(|m| m.user_id.as_str()).collect::<Vec<_>>(), vec![u2.as_str(), u1.as_str()]);

    // 偏移 1 后取 2 条：u1 → u3，验证 OFFSET 生效。
    let second_page = storage.get_members_page(&room_id, 2, 1).await.unwrap();
    assert_eq!(second_page.iter().map(|m| m.user_id.as_str()).collect::<Vec<_>>(), vec![u1.as_str(), u3.as_str()]);

    // 偏移超过总数返回空，而不是回退成全量。
    let beyond = storage.get_members_page(&room_id, 2, 100).await.unwrap();
    assert!(beyond.is_empty());

    cleanup_summary_data(&pool, &suffix).await;
}
