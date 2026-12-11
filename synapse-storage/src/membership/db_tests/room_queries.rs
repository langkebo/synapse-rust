use super::*;

// ── 7. remove_member ──────────────────────────────────────────

#[tokio::test]
async fn test_remove_member() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_remove_{suffix}:localhost");
    let room_id = format!("!room_remove_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    storage.add_member(&room_id, &user_id, "join", None, None, None, None).await.unwrap();
    assert!(storage.is_member(&room_id, &user_id).await.unwrap());

    storage.remove_member(&room_id, &user_id, None).await.unwrap();

    // Should no longer be a member
    assert!(!storage.is_member(&room_id, &user_id).await.unwrap());
    let m = storage.get_member(&room_id, &user_id).await.unwrap();
    assert!(m.is_some());
    assert_eq!(m.unwrap().membership, "leave");

    cleanup_membership_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_remove_member_idempotent() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_rm_idem_{suffix}:localhost");
    let room_id = format!("!room_rm_idem_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    storage.add_member(&room_id, &user_id, "leave", None, None, None, None).await.unwrap();
    // Removing an already-left member should not panic/error
    let result = storage.remove_member(&room_id, &user_id, None).await;
    assert!(result.is_ok());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 8. forget_member / is_forgotten ────────────────────────────

#[tokio::test]
async fn test_forget_member() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_forget_{suffix}:localhost");
    let room_id = format!("!room_forget_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    // Join then leave, then forget
    storage.add_member(&room_id, &user_id, "join", None, None, None, None).await.unwrap();
    storage.remove_member(&room_id, &user_id, None).await.unwrap();

    storage.forget_member(&room_id, &user_id, None).await.unwrap();

    assert!(storage.is_forgotten(&room_id, &user_id).await.unwrap());

    cleanup_membership_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_is_forgotten_returns_false() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_not_fgt_{suffix}:localhost");
    let room_id = format!("!room_not_fgt_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    storage.add_member(&room_id, &user_id, "join", None, None, None, None).await.unwrap();

    // Not forgotten (still join)
    assert!(!storage.is_forgotten(&room_id, &user_id).await.unwrap());

    // Non-existent member
    assert!(!storage.is_forgotten(&room_id, "@noone:localhost").await.unwrap());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 9. get_shared_room_users ───────────────────────────────────

#[tokio::test]
async fn test_get_shared_room_users_shared() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@mem_share_a_{suffix}:localhost");
    let user_b = format!("@mem_share_b_{suffix}:localhost");
    let room_id = format!("!room_share_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    storage.add_member(&room_id, &user_a, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_id, &user_b, "join", None, None, None, None).await.unwrap();

    let shared = storage.get_shared_room_users(&user_a).await.unwrap();
    assert_eq!(shared.len(), 1);
    assert!(shared.contains(&user_b));

    cleanup_membership_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_shared_room_users_no_shared() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@mem_noshare_{suffix}:localhost");
    let room_id = format!("!room_noshare_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_a).await;

    storage.add_member(&room_id, &user_a, "join", None, None, None, None).await.unwrap();

    let shared = storage.get_shared_room_users(&user_a).await.unwrap();
    assert!(shared.is_empty());

    cleanup_membership_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_shared_users_limited_bounds_in_sql() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@mem_lim_a_{suffix}:localhost");
    let user_b = format!("@mem_lim_b_{suffix}:localhost");
    let user_c = format!("@mem_lim_c_{suffix}:localhost");
    let room_id = format!("!room_lim_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    for user in [&user_a, &user_b, &user_c] {
        ensure_test_user(&pool, user).await;
        storage.add_member(&room_id, user, "join", None, None, None, None).await.unwrap();
    }

    let bounded = storage.get_shared_users_limited(&user_a, 2).await.unwrap();
    assert_eq!(
        bounded,
        vec![user_b.clone(), user_c.clone()],
        "PRF-06: ORDER BY user_id keeps the subset deterministic"
    );
    assert!(storage.get_shared_users_limited(&user_a, 0).await.unwrap().is_empty());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 9b. get_users_no_longer_sharing_rooms_since (MSC4262 LEFT_ROOM) ──

#[tokio::test]
async fn test_left_room_reports_a_user_who_left_a_room_i_still_joined() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let me = format!("@mem_left_me_{suffix}:localhost");
    let alice = format!("@mem_left_alice_{suffix}:localhost");
    let bob = format!("@mem_left_bob_{suffix}:localhost");
    let room_shared = format!("!room_left_shared_{suffix}:localhost");
    let room_other = format!("!room_left_other_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_shared).await;
    ensure_test_room(&pool, &room_other).await;
    for user in [&me, &alice, &bob] {
        ensure_test_user(&pool, user).await;
    }

    const JOINED: i64 = 1_000;
    const SINCE: i64 = 1_500;
    const LEFT: i64 = 2_000;

    insert_membership_row(&pool, &room_shared, &me, "join", Some(JOINED), JOINED).await;
    insert_membership_row(&pool, &room_shared, &alice, "join", Some(JOINED), JOINED).await;
    insert_membership_row(&pool, &room_shared, &bob, "leave", Some(JOINED), LEFT).await;
    insert_membership_row(&pool, &room_other, &me, "join", Some(JOINED), JOINED).await;
    insert_membership_row(&pool, &room_other, &bob, "join", Some(JOINED), LEFT).await;

    // bob still shares `room_other`, so nothing is reported yet.
    let users = storage.get_users_no_longer_sharing_rooms_since(&me, SINCE).await.unwrap();
    assert!(users.is_empty(), "still sharing a room must suppress LEFT_ROOM: {users:?}");

    sqlx::query("DELETE FROM room_memberships WHERE room_id = $1 AND user_id = $2")
        .bind(&room_other)
        .bind(&bob)
        .execute(pool.as_ref())
        .await
        .unwrap();

    let users = storage.get_users_no_longer_sharing_rooms_since(&me, SINCE).await.unwrap();
    assert_eq!(users, vec![bob]);

    cleanup_membership_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_left_room_reports_room_mates_after_i_left() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let me = format!("@mem_dep_me_{suffix}:localhost");
    let alice = format!("@mem_dep_alice_{suffix}:localhost");
    let carol = format!("@mem_dep_carol_{suffix}:localhost");
    let dave = format!("@mem_dep_dave_{suffix}:localhost");
    let eve = format!("@mem_dep_eve_{suffix}:localhost");
    let room_left = format!("!room_dep_left_{suffix}:localhost");
    let room_other = format!("!room_dep_other_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_left).await;
    ensure_test_room(&pool, &room_other).await;
    for user in [&me, &alice, &carol, &dave, &eve] {
        ensure_test_user(&pool, user).await;
    }

    const JOINED: i64 = 1_000;
    const SINCE: i64 = 2_500;
    const MY_LEAVE: i64 = 3_000;
    const JOINED_LATER: i64 = 4_000;

    insert_membership_row(&pool, &room_left, &me, "leave", Some(JOINED), MY_LEAVE).await;
    insert_membership_row(&pool, &room_left, &alice, "join", Some(JOINED), JOINED).await;
    insert_membership_row(&pool, &room_left, &carol, "join", Some(JOINED_LATER), JOINED_LATER).await;
    insert_membership_row(&pool, &room_left, &dave, "join", Some(JOINED), JOINED).await;
    // Invite-only membership never became a joined room, so it must not leak.
    insert_membership_row(&pool, &room_left, &eve, "invite", None, JOINED).await;
    insert_membership_row(&pool, &room_other, &me, "join", Some(JOINED), JOINED).await;
    insert_membership_row(&pool, &room_other, &dave, "join", Some(JOINED), JOINED).await;

    let mut users = storage.get_users_no_longer_sharing_rooms_since(&me, SINCE).await.unwrap();
    users.sort();
    assert_eq!(users, vec![alice], "only room mates present before my leave, minus still-shared users");

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 10. remove_all_members ─────────────────────────────────────

#[tokio::test]
async fn test_remove_all_members() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@mem_clr_a_{suffix}:localhost");
    let user_b = format!("@mem_clr_b_{suffix}:localhost");
    let room_id = format!("!room_clr_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    storage.add_member(&room_id, &user_a, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_id, &user_b, "join", None, None, None, None).await.unwrap();

    let count_before = storage.get_room_member_count(&room_id).await.unwrap();
    assert_eq!(count_before, 2);

    storage.remove_all_members(&room_id).await.unwrap();

    let members = storage.get_room_members(&room_id, "join").await.unwrap();
    assert!(members.is_empty());

    // Idempotent
    let result = storage.remove_all_members(&room_id).await;
    assert!(result.is_ok());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 11. ban_member / unban_member ──────────────────────────────

#[tokio::test]
async fn test_ban_and_unban_member() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_ban_{suffix}:localhost");
    let banned_by = format!("@admin_{suffix}:localhost");
    let room_id = format!("!room_ban_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    ensure_test_user(&pool, &banned_by).await;

    // Ban (works even without prior add_member)
    storage.ban_member(&room_id, &user_id, &banned_by).await.unwrap();

    let m = storage.get_member(&room_id, &user_id).await.unwrap().unwrap();
    assert_eq!(m.membership, "ban");
    assert_eq!(m.banned_by.as_deref(), Some(banned_by.as_str()));

    // Unban
    storage.unban_member(&room_id, &user_id).await.unwrap();

    let m = storage.get_member(&room_id, &user_id).await.unwrap().unwrap();
    assert_eq!(m.membership, "leave");
    assert!(m.banned_by.is_none());

    cleanup_membership_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_ban_member_idempotent() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_ban2_{suffix}:localhost");
    let admin = format!("@admin2_{suffix}:localhost");
    let room_id = format!("!room_ban2_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;
    ensure_test_user(&pool, &admin).await;

    storage.ban_member(&room_id, &user_id, &admin).await.unwrap();
    // Banning again should not fail
    let result = storage.ban_member(&room_id, &user_id, &admin).await;
    assert!(result.is_ok());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 12. get_joined_rooms ───────────────────────────────────────

#[tokio::test]
async fn test_get_joined_rooms_multiple() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_jrooms_{suffix}:localhost");
    let room_1 = format!("!room_jr1_{suffix}:localhost");
    let room_2 = format!("!room_jr2_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_1).await;
    ensure_test_room(&pool, &room_2).await;
    ensure_test_user(&pool, &user_id).await;

    storage.add_member(&room_1, &user_id, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_2, &user_id, "join", None, None, None, None).await.unwrap();

    let rooms = storage.get_joined_rooms(&user_id).await.unwrap();
    assert_eq!(rooms.len(), 2);
    assert!(rooms.contains(&room_1));
    assert!(rooms.contains(&room_2));

    cleanup_membership_data(&pool, &suffix).await;
}

#[tokio::test]
async fn test_get_joined_rooms_empty() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_nojr_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_user(&pool, &user_id).await;

    let rooms = storage.get_joined_rooms(&user_id).await.unwrap();
    assert!(rooms.is_empty());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 13. get_sync_rooms ─────────────────────────────────────────

#[tokio::test]
async fn test_get_sync_rooms() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_sync_{suffix}:localhost");
    let room_1 = format!("!room_sync1_{suffix}:localhost");
    let room_2 = format!("!room_sync2_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_1).await;
    ensure_test_room(&pool, &room_2).await;
    ensure_test_user(&pool, &user_id).await;

    storage.add_member(&room_1, &user_id, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_2, &user_id, "join", None, None, None, None).await.unwrap();
    // Leave room_2
    storage.remove_member(&room_2, &user_id, None).await.unwrap();

    // Without leave
    let rooms = storage.get_sync_rooms(&user_id, false).await.unwrap();
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].membership, "join");

    // With leave
    let rooms = storage.get_sync_rooms(&user_id, true).await.unwrap();
    assert_eq!(rooms.len(), 2);
    let memberships: Vec<&str> = rooms.iter().map(|r| r.membership.as_str()).collect();
    assert!(memberships.contains(&"join"));
    assert!(memberships.contains(&"leave"));

    cleanup_membership_data(&pool, &suffix).await;
}

/// Every membership that has its own `/sync` section must be returned here.
///
/// `get_sync_rooms` is the **only** producer of the list `/sync` turns into
/// `rooms.join` / `rooms.invite` / `rooms.knock` / `rooms.leave`
/// (`sync_service::room_sections_from_memberships`), so a membership filtered
/// out here can never reach its section: an invited (or knocking) user sees
/// nothing at all, and the whole `invite_state` / `knock_state` rendering
/// pipeline in `sync_service::response` becomes unreachable.
#[tokio::test]
async fn test_get_sync_rooms_includes_invite_and_knock() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_sync_all_{suffix}:localhost");
    let room_join = format!("!room_sync_join_{suffix}:localhost");
    let room_invite = format!("!room_sync_invite_{suffix}:localhost");
    let room_knock = format!("!room_sync_knock_{suffix}:localhost");
    let room_leave = format!("!room_sync_leave_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    for room in [&room_join, &room_invite, &room_knock, &room_leave] {
        ensure_test_room(&pool, room).await;
    }
    ensure_test_user(&pool, &user_id).await;

    storage.add_member(&room_join, &user_id, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_invite, &user_id, "invite", None, None, None, None).await.unwrap();
    storage.add_member(&room_knock, &user_id, "knock", None, None, None, None).await.unwrap();
    storage.add_member(&room_leave, &user_id, "leave", None, None, None, None).await.unwrap();

    // `include_leave = false` is the default `/sync` filter: join, invite and
    // knock all still have a section of their own.
    let rooms = storage.get_sync_rooms(&user_id, false).await.unwrap();
    let memberships: Vec<&str> = rooms.iter().map(|r| r.membership.as_str()).collect();
    for expected in ["join", "invite", "knock"] {
        assert!(memberships.contains(&expected), "`{expected}` must reach /sync, got {memberships:?}");
    }
    assert!(!memberships.contains(&"leave"), "leave is opt-in, got {memberships:?}");

    let rooms = storage.get_sync_rooms(&user_id, true).await.unwrap();
    let memberships: Vec<&str> = rooms.iter().map(|r| r.membership.as_str()).collect();
    for expected in ["join", "invite", "knock", "leave"] {
        assert!(memberships.contains(&expected), "`{expected}` must be present, got {memberships:?}");
    }

    cleanup_membership_data(&pool, &suffix).await;
}
