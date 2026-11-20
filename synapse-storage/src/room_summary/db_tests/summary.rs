//! room summary 的 CRUD / 查询用例（create/get/update/alias/room_type/delete/批量查询）。

use super::*;

// ── create_summary ──────────────────────────────────────────────

#[tokio::test]
async fn test_create_summary_with_all_fields() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_cs_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    let request = CreateRoomSummaryRequest {
        room_id: room_id.clone(),
        room_type: Some("m.space".to_string()),
        name: Some("My Test Room".to_string()),
        topic: Some("Testing room summary".to_string()),
        avatar_url: Some("mxc://test.org/avatar".to_string()),
        canonical_alias: Some("#myroom:localhost".to_string()),
        join_rule: Some("invite".to_string()),
        history_visibility: Some("joined".to_string()),
        guest_access: Some("can_join".to_string()),
        is_direct: Some(false),
        is_space: Some(true),
    };

    let summary = storage.create_summary(request).await.unwrap();

    assert!(summary.id.is_some());
    assert_eq!(summary.room_id, room_id);
    assert_eq!(summary.room_type.as_deref(), Some("m.space"));
    assert_eq!(summary.name.as_deref(), Some("My Test Room"));
    assert_eq!(summary.topic.as_deref(), Some("Testing room summary"));
    assert_eq!(summary.avatar_url.as_deref(), Some("mxc://test.org/avatar"));
    assert_eq!(summary.canonical_alias.as_deref(), Some("#myroom:localhost"));
    assert_eq!(summary.join_rule, "invite");
    assert_eq!(summary.history_visibility, "joined");
    assert_eq!(summary.guest_access, "can_join");
    assert!(!summary.is_direct);
    assert!(summary.is_space);
    assert!(!summary.is_encrypted);
    assert_eq!(summary.member_count, Some(0));
    assert_eq!(summary.joined_member_count, Some(0));
    assert_eq!(summary.invited_member_count, Some(0));
    assert!(summary.created_ts.is_some());
    assert_eq!(summary.updated_ts, summary.created_ts);

    cleanup_summary_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_create_summary_default_values() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_csd_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    let request = CreateRoomSummaryRequest {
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
    };

    let summary = storage.create_summary(request).await.unwrap();

    assert_eq!(summary.room_id, room_id);
    assert_eq!(summary.join_rule, "invite");
    assert_eq!(summary.history_visibility, "shared");
    assert_eq!(summary.guest_access, "forbidden");
    assert!(!summary.is_direct);
    assert!(!summary.is_space);
    assert_eq!(summary.unread_notifications, 0);
    assert_eq!(summary.unread_highlight, 0);

    cleanup_summary_data(&pool, &suffix).await;
}

// ── get_summary ─────────────────────────────────────────────────

#[tokio::test]
async fn test_get_summary_found() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_gs_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: Some("Found Me".to_string()),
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

    let found = storage.get_summary(&room_id).await.unwrap();
    assert!(found.is_some());
    assert_eq!(found.unwrap().name.as_deref(), Some("Found Me"));

    cleanup_summary_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_summary_not_found() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let nonexistent = format!("!nonexistent_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;

    let storage = RoomSummaryStorage::new(&pool);
    let result = storage.get_summary(&nonexistent).await.unwrap();
    assert!(result.is_none());

    cleanup_summary_data(&pool, &suffix).await;
}

// ── update_summary ──────────────────────────────────────────────

#[tokio::test]
async fn test_update_summary_updates_fields() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_us_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: None,
            name: Some("Original".to_string()),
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

    let updated = storage
        .update_summary(
            &room_id,
            UpdateRoomSummaryRequest {
                name: Some("Updated Name".to_string()),
                topic: Some("Updated Topic".to_string()),
                is_encrypted: Some(true),
                last_event_ts: Some(1_700_000_000_000i64),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(updated.name.as_deref(), Some("Updated Name"));
    assert_eq!(updated.topic.as_deref(), Some("Updated Topic"));
    assert!(updated.is_encrypted);
    assert_eq!(updated.last_event_ts, Some(1_700_000_000_000i64));

    cleanup_summary_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_update_summary_keeps_unchanged_fields() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_usk_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: Some("m.room".to_string()),
            name: Some("Keep".to_string()),
            topic: Some("Keep topic".to_string()),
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

    let updated = storage
        .update_summary(&room_id, UpdateRoomSummaryRequest { name: Some("New Name".to_string()), ..Default::default() })
        .await
        .unwrap();

    assert_eq!(updated.name.as_deref(), Some("New Name"));
    // unchanged fields should stay
    assert_eq!(updated.topic.as_deref(), Some("Keep topic"));
    assert_eq!(updated.room_type.as_deref(), Some("m.room"));

    cleanup_summary_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_update_summary_not_found() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_usnf_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;

    let storage = RoomSummaryStorage::new(&pool);
    let result = storage
        .update_summary(&room_id, UpdateRoomSummaryRequest { name: Some("Ghost".to_string()), ..Default::default() })
        .await;

    assert!(result.is_err());

    cleanup_summary_data(&pool, &suffix).await;
}

// ── set_canonical_alias ─────────────────────────────────────────

#[tokio::test]
async fn test_set_canonical_alias_sets_and_clears() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_sca_{suffix}:localhost");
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

    // Set alias
    let summary = storage.set_canonical_alias(&room_id, Some("#testalias:localhost")).await.unwrap();
    assert_eq!(summary.canonical_alias.as_deref(), Some("#testalias:localhost"));

    // Clear alias
    let summary = storage.set_canonical_alias(&room_id, None).await.unwrap();
    assert!(summary.canonical_alias.is_none());

    cleanup_summary_data(&pool, &suffix).await;
}

// ── set_room_type ───────────────────────────────────────────────

/// B7：`m.room.create` 的 `type`（`m.space`、自定义应用类型…）投影到
/// `room_summaries.room_type`。create 事件可能早于任何其它 summary 写入被投影，
/// 因此行不存在时必须自行物化。
#[tokio::test]
async fn test_set_room_type_materialises_missing_summary() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_srt_new_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    assert!(storage.get_summary(&room_id).await.unwrap().is_none());

    storage.set_room_type(&room_id, Some("m.space")).await.unwrap();

    let summary = storage.get_summary(&room_id).await.unwrap().expect("summary 应被物化");
    assert_eq!(summary.room_type.as_deref(), Some("m.space"));
    assert!(summary.is_space, "m.space 必须同时打开 is_space");

    cleanup_summary_data(&pool, &suffix).await;
}

/// B7：`type` 缺失（普通会话）意味着「无类型」，不得覆盖已有类型，也不得把
/// `is_space` 打开/关掉；自定义类型不是 space。
#[tokio::test]
async fn test_set_room_type_none_keeps_existing_value() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_srt_none_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    storage
        .create_summary(CreateRoomSummaryRequest {
            room_id: room_id.clone(),
            room_type: Some("m.space".to_string()),
            name: None,
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            join_rule: None,
            history_visibility: None,
            guest_access: None,
            is_direct: None,
            is_space: Some(true),
        })
        .await
        .unwrap();

    // 无类型的 create 事件不得把已有类型抹掉
    storage.set_room_type(&room_id, None).await.unwrap();
    let summary = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(summary.room_type.as_deref(), Some("m.space"));
    assert!(summary.is_space);

    // 自定义应用类型覆盖旧值，且不是 space
    storage.set_room_type(&room_id, Some("io.example.app")).await.unwrap();
    let summary = storage.get_summary(&room_id).await.unwrap().unwrap();
    assert_eq!(summary.room_type.as_deref(), Some("io.example.app"));
    assert!(!summary.is_space, "自定义类型不是 space");

    cleanup_summary_data(&pool, &suffix).await;
}

// ── delete_summary ──────────────────────────────────────────────

#[tokio::test]
async fn test_delete_summary_removes_record() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_ds_{suffix}:localhost");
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

    storage.delete_summary(&room_id).await.unwrap();
    let result = storage.get_summary(&room_id).await.unwrap();
    assert!(result.is_none());

    // Idempotent — second delete should not error
    storage.delete_summary(&room_id).await.unwrap();

    cleanup_summary_data(&pool, &suffix).await;
}

// ── get_summaries_by_ids ────────────────────────────────────────

#[tokio::test]
async fn test_get_summaries_by_ids_multiple() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_a = format!("!rs_gsi_a_{suffix}:localhost");
    let room_b = format!("!rs_gsi_b_{suffix}:localhost");
    let room_c = format!("!rs_gsi_c_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_a).await;
    ensure_test_room(&pool, &room_b).await;
    ensure_test_room(&pool, &room_c).await;

    let storage = RoomSummaryStorage::new(&pool);
    let req = |id: &str| CreateRoomSummaryRequest {
        room_id: id.to_string(),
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
    };
    storage.create_summary(req(&room_a)).await.unwrap();
    storage.create_summary(req(&room_b)).await.unwrap();
    storage.create_summary(req(&room_c)).await.unwrap();

    let ids = vec![room_a.clone(), room_b.clone(), room_c.clone()];
    let results = storage.get_summaries_by_ids(&ids).await.unwrap();
    assert_eq!(results.len(), 3);

    // Partial — one matching
    let partial = storage.get_summaries_by_ids(std::slice::from_ref(&room_a)).await.unwrap();
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].room_id, room_a);

    // Empty input
    let empty: Vec<String> = vec![];
    let results = storage.get_summaries_by_ids(&empty).await.unwrap();
    assert!(results.is_empty());

    cleanup_summary_data(&pool, &suffix).await;
}

// ── get_summaries_for_user ──────────────────────────────────────

#[tokio::test]
async fn test_get_summaries_for_user_returns_joined_rooms() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_a = format!("!rs_gsu_a_{suffix}:localhost");
    let room_b = format!("!rs_gsu_b_{suffix}:localhost");
    let user_id = format!("@rs_gsu_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_a).await;
    ensure_test_room(&pool, &room_b).await;
    ensure_test_user(&pool, &user_id).await;

    let storage = RoomSummaryStorage::new(&pool);
    let req = |id: &str| CreateRoomSummaryRequest {
        room_id: id.to_string(),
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
    };
    storage.create_summary(req(&room_a)).await.unwrap();
    storage.create_summary(req(&room_b)).await.unwrap();

    // Add user to room_a only
    storage
        .add_member(CreateSummaryMemberRequest {
            room_id: room_a.clone(),
            user_id: user_id.clone(),
            display_name: Some("TestUser".to_string()),
            avatar_url: None,
            membership: "join".to_string(),
            is_hero: None,
            last_active_ts: None,
        })
        .await
        .unwrap();

    let summaries = storage.get_summaries_for_user(&user_id).await.unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].room_id, room_a);

    cleanup_summary_data(&pool, &suffix).await;
}
