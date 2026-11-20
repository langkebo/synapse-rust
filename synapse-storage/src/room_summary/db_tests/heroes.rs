//! hero 用户相关用例（get_heroes / get_heroes_batch / hero candidates / set_hero_members）。

use super::*;

// ── get_heroes ──────────────────────────────────────────────────

#[tokio::test]
async fn test_get_heroes_ordered_and_limited() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_gh_{suffix}:localhost");
    let u1 = format!("@rs_gh1_{suffix}:localhost");
    let u2 = format!("@rs_gh2_{suffix}:localhost");
    let u3 = format!("@rs_gh3_{suffix}:localhost");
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
                    last_active_ts: Some(1_700_000_000_001i64),
                },
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u2.clone(),
                    display_name: None,
                    avatar_url: None,
                    membership: "join".to_string(),
                    is_hero: Some(true),
                    last_active_ts: Some(1_700_000_000_000i64),
                },
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u3.clone(),
                    display_name: None,
                    avatar_url: None,
                    membership: "invite".to_string(),
                    is_hero: Some(false),
                    last_active_ts: None,
                },
            ],
        )
        .await
        .unwrap();

    // u3 is invited, so should be excluded from heroes (only 'join')
    let heroes = storage.get_heroes(&room_id, 10).await.unwrap();
    assert_eq!(heroes.len(), 2);
    // Heroes (is_hero=true) first
    assert!(heroes[0].is_hero);
    assert_eq!(heroes[0].user_id, u2);

    // Respect limit
    let limited = storage.get_heroes(&room_id, 1).await.unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].user_id, u2);

    cleanup_summary_data(&pool, &suffix).await;
}

// ── get_heroes_batch ────────────────────────────────────────────

#[tokio::test]
async fn test_get_heroes_batch_multiple_rooms() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_a = format!("!rs_ghb_a_{suffix}:localhost");
    let room_b = format!("!rs_ghb_b_{suffix}:localhost");
    let u1 = format!("@rs_ghb1_{suffix}:localhost");
    let u2 = format!("@rs_ghb2_{suffix}:localhost");
    cleanup_summary_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_a).await;
    ensure_test_room(&pool, &room_b).await;
    ensure_test_user(&pool, &u1).await;
    ensure_test_user(&pool, &u2).await;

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

    // Add member to room_a only
    storage
        .add_member(CreateSummaryMemberRequest {
            room_id: room_a.clone(),
            user_id: u1.clone(),
            display_name: None,
            avatar_url: None,
            membership: "join".to_string(),
            is_hero: Some(true),
            last_active_ts: None,
        })
        .await
        .unwrap();

    let result = storage.get_heroes_batch(&[room_a.clone(), room_b.clone()], 10).await.unwrap();
    assert_eq!(result.len(), 2);
    assert_eq!(result[&room_a].len(), 1);
    assert_eq!(result[&room_a][0].user_id, u1);
    assert!(result[&room_b].is_empty());

    // Empty input
    let empty_result = storage.get_heroes_batch(&[], 10).await.unwrap();
    assert!(empty_result.is_empty());

    cleanup_summary_data(&pool, &suffix).await;
}

// ── get_hero_candidates ─────────────────────────────────────────

#[tokio::test]
async fn test_get_hero_candidates_returns_joined_sorted() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_ghc_{suffix}:localhost");
    let u1 = format!("@rs_ghc1_{suffix}:localhost");
    let u2 = format!("@rs_ghc2_{suffix}:localhost");
    let u3 = format!("@rs_ghc3_{suffix}:localhost");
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
                    last_active_ts: Some(1_700_000_000_003i64),
                },
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u2.clone(),
                    display_name: None,
                    avatar_url: None,
                    membership: "join".to_string(),
                    is_hero: Some(true),
                    last_active_ts: Some(1_700_000_000_001i64),
                },
                CreateSummaryMemberRequest {
                    room_id: room_id.clone(),
                    user_id: u3.clone(),
                    display_name: None,
                    avatar_url: None,
                    membership: "leave".to_string(),
                    is_hero: Some(false),
                    last_active_ts: Some(1_700_000_000_002i64),
                },
            ],
        )
        .await
        .unwrap();

    // Candidates include all joined members, sorted by last_active_ts DESC
    let candidates = storage.get_hero_candidates(&room_id, 10).await.unwrap();
    // u3 is 'leave', so excluded; u1 and u2 are 'join'
    assert_eq!(candidates.len(), 2);
    // Most recently active first
    assert_eq!(candidates[0].user_id, u1);
    assert_eq!(candidates[1].user_id, u2);

    // Respect limit
    let limited = storage.get_hero_candidates(&room_id, 1).await.unwrap();
    assert_eq!(limited.len(), 1);

    cleanup_summary_data(&pool, &suffix).await;
}

// ── set_hero_members ────────────────────────────────────────────

#[tokio::test]
async fn test_set_hero_members_updates_flags() {
    let (_isolated, pool) = test_pool().await;
    let suffix = make_suffix();
    let room_id = format!("!rs_shm_{suffix}:localhost");
    let u1 = format!("@rs_shm1_{suffix}:localhost");
    let u2 = format!("@rs_shm2_{suffix}:localhost");
    let u3 = format!("@rs_shm3_{suffix}:localhost");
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
                    is_hero: Some(true),
                    last_active_ts: None,
                },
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

    // Set only u2 and u3 as heroes (u1 gets removed)
    storage.set_hero_members(&room_id, &[u2.clone(), u3.clone()]).await.unwrap();

    let members = storage.get_members(&room_id).await.unwrap();
    let hero_count = members.iter().filter(|m| m.is_hero).count();
    assert_eq!(hero_count, 2);
    let u1_member = members.iter().find(|m| m.user_id == u1).unwrap();
    assert!(!u1_member.is_hero);
    let u2_member = members.iter().find(|m| m.user_id == u2).unwrap();
    assert!(u2_member.is_hero);
    let u3_member = members.iter().find(|m| m.user_id == u3).unwrap();
    assert!(u3_member.is_hero);

    cleanup_summary_data(&pool, &suffix).await;
}
