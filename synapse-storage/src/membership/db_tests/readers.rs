use super::*;

// ── 14. get_membership_state ───────────────────────────────────

#[tokio::test]
async fn test_get_membership_state() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_state_{suffix}:localhost");
    let room_id = format!("!room_state_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    // No membership
    let state = storage.get_membership_state(&room_id, &user_id).await.unwrap();
    assert!(state.is_none());

    // Join
    storage.add_member(&room_id, &user_id, "join", None, None, None, None).await.unwrap();
    let state = storage.get_membership_state(&room_id, &user_id).await.unwrap();
    assert_eq!(state.as_deref(), Some("join"));

    // Leave
    storage.remove_member(&room_id, &user_id, None).await.unwrap();
    let state = storage.get_membership_state(&room_id, &user_id).await.unwrap();
    assert_eq!(state.as_deref(), Some("leave"));

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 15. get_joined_room_count ──────────────────────────────────

#[tokio::test]
async fn test_get_joined_room_count() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_jrcount_{suffix}:localhost");
    let room_a = format!("!room_jrc_a_{suffix}:localhost");
    let room_b = format!("!room_jrc_b_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_a).await;
    ensure_test_room(&pool, &room_b).await;
    ensure_test_user(&pool, &user_id).await;

    // Zero
    let count = storage.get_joined_room_count(&user_id).await.unwrap();
    assert_eq!(count, 0);

    // With rooms
    storage.add_member(&room_a, &user_id, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_b, &user_id, "join", None, None, None, None).await.unwrap();
    let count = storage.get_joined_room_count(&user_id).await.unwrap();
    assert_eq!(count, 2);

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 16. is_member ──────────────────────────────────────────────

#[tokio::test]
async fn test_is_member() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_ismem_{suffix}:localhost");
    let room_id = format!("!room_ismem_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    // Not a member yet
    assert!(!storage.is_member(&room_id, &user_id).await.unwrap());

    // Join
    storage.add_member(&room_id, &user_id, "join", None, None, None, None).await.unwrap();
    assert!(storage.is_member(&room_id, &user_id).await.unwrap());

    // Leave
    storage.remove_member(&room_id, &user_id, None).await.unwrap();
    assert!(!storage.is_member(&room_id, &user_id).await.unwrap());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 17. get_room_member ────────────────────────────────────────

#[tokio::test]
async fn test_get_room_member() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_rmem_{suffix}:localhost");
    let room_id = format!("!room_rmem_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    // Not found
    let m = storage.get_room_member(&room_id, &user_id).await.unwrap();
    assert!(m.is_none());

    // Found
    storage.add_member(&room_id, &user_id, "join", None, None, None, None).await.unwrap();
    let m = storage.get_room_member(&room_id, &user_id).await.unwrap();
    assert!(m.is_some());
    assert_eq!(m.unwrap().membership, "join");

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 18. get_joined_members ─────────────────────────────────────

#[tokio::test]
async fn test_get_joined_members() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@mem_jm_a_{suffix}:localhost");
    let user_b = format!("@mem_jm_b_{suffix}:localhost");
    let room_id = format!("!room_jm_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    // Join only
    storage.add_member(&room_id, &user_a, "join", None, None, None, None).await.unwrap();
    // Invite (should NOT be in joined members)
    storage.add_member(&room_id, &user_b, "invite", None, None, None, None).await.unwrap();

    let joined = storage.get_joined_members(&room_id).await.unwrap();
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].user_id, user_a);

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 19. get_joined_member ──────────────────────────────────────

#[tokio::test]
async fn test_get_joined_member() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_id = format!("@mem_jm_one_{suffix}:localhost");
    let room_id = format!("!room_jm_one_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_id).await;

    storage.add_member(&room_id, &user_id, "join", None, None, None, None).await.unwrap();

    // Found for join
    let m = storage.get_joined_member(&room_id, &user_id).await.unwrap();
    assert!(m.is_some());
    assert_eq!(m.unwrap().membership, "join");

    // Leave the room
    storage.remove_member(&room_id, &user_id, None).await.unwrap();

    // Not found for leave
    let m = storage.get_joined_member(&room_id, &user_id).await.unwrap();
    assert!(m.is_none());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 20. share_common_room ──────────────────────────────────────

#[tokio::test]
async fn test_share_common_room() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@mem_scr_a_{suffix}:localhost");
    let user_b = format!("@mem_scr_b_{suffix}:localhost");
    let user_c = format!("@mem_scr_c_{suffix}:localhost");
    let room_id = format!("!room_scr_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;
    ensure_test_user(&pool, &user_c).await;

    storage.add_member(&room_id, &user_a, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_id, &user_b, "join", None, None, None, None).await.unwrap();

    // Shares common room
    assert!(storage.share_common_room(&user_a, &user_b).await.unwrap());

    // Does not share (user_c not in any room)
    assert!(!storage.share_common_room(&user_a, &user_c).await.unwrap());

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 21. get_membership_history ─────────────────────────────────

#[tokio::test]
async fn test_get_membership_history() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let user_a = format!("@mem_hist_a_{suffix}:localhost");
    let user_b = format!("@mem_hist_b_{suffix}:localhost");
    let room_id = format!("!room_hist_{suffix}:localhost");

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;
    ensure_test_user(&pool, &user_a).await;
    ensure_test_user(&pool, &user_b).await;

    storage.add_member(&room_id, &user_a, "join", None, None, None, None).await.unwrap();
    storage.add_member(&room_id, &user_b, "invite", None, None, None, None).await.unwrap();

    let history = storage.get_membership_history(&room_id, 10).await.unwrap();
    assert_eq!(history.len(), 2);
    // Ordered by updated_ts DESC — most recent first
    assert_eq!(history[0].user_id, user_b);
    assert_eq!(history[1].user_id, user_a);

    // Limit
    let limited = storage.get_membership_history(&room_id, 1).await.unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].user_id, user_b);

    cleanup_membership_data(&pool, &suffix).await;
}

// ── 22. STO-06: unpaginated readers fail closed over the cap ────

/// `get_joined_members` / `get_room_members_with_profiles` must not materialise
/// an unbounded row set: one row past [`MAX_UNPAGINATED_MEMBERS`] is an explicit
/// error, so a huge public room cannot turn a single request into an OOM.
#[tokio::test]
async fn test_unpaginated_member_readers_fail_closed_over_cap() {
    let (_isolated, pool) = test_pool().await;
    let storage = RoomMemberStorage::new(&pool, "localhost");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!room_cap_{suffix}:localhost");
    let now = current_timestamp_millis();

    cleanup_membership_data(&pool, &suffix).await;
    ensure_test_room(&pool, &room_id).await;

    let over_cap = (MAX_UNPAGINATED_MEMBERS + 1) as i32;
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) \
         SELECT format('@bulk_%s_%s:localhost', g, $1::text), format('bulk_%s_%s', g, $1::text), $2 \
         FROM generate_series(1, $3::int) AS g",
    )
    .bind(&suffix)
    .bind(now)
    .bind(over_cap)
    .execute(pool.as_ref())
    .await
    .expect("bulk insert users");
    sqlx::query(
        "INSERT INTO room_memberships (room_id, user_id, membership, joined_ts) \
         SELECT $1, format('@bulk_%s_%s:localhost', g, $2::text), 'join', $3 \
         FROM generate_series(1, $4::int) AS g",
    )
    .bind(&room_id)
    .bind(&suffix)
    .bind(now)
    .bind(over_cap)
    .execute(pool.as_ref())
    .await
    .expect("bulk insert memberships");

    let err = storage.get_joined_members(&room_id).await.expect_err("over-cap room must error");
    assert!(matches!(err, sqlx::Error::Protocol(_)), "unexpected error: {err:?}");
    let err = storage.get_room_members_with_profiles(&room_id, "join").await.expect_err("over-cap room must error");
    assert!(matches!(err, sqlx::Error::Protocol(_)), "unexpected error: {err:?}");

    cleanup_membership_data(&pool, &suffix).await;
}
