//! room 过滤器 / invited 列 / A3 bump_event_types 语义用例。

use super::*;

#[tokio::test]
async fn test_get_rooms_for_list_with_filters() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    // One encrypted room, one unencrypted
    for (is_encrypted, bump) in [(true, 1000), (false, 900)] {
        let room_id = unique_id("!room");
        storage
            .upsert_room(
                &user_id,
                &device_id,
                &room_id,
                None,
                Some(list_key),
                bump,
                0,
                0,
                false,
                is_encrypted,
                false,
                false,
                None,
                None,
                1000,
            )
            .await
            .unwrap();
    }

    let filters = SlidingSyncFilters { is_encrypted: Some(true), ..Default::default() };
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: &device_id,
        conn_id: None,
        list_key,
        start: 0,
        end: 9,
        filters: Some(&filters),
    };
    let rooms = storage.get_rooms_for_list(query).await.expect("get_rooms_for_list with filters");
    assert_eq!(rooms.len(), 1);
    assert!(rooms[0].is_encrypted);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_get_rooms_for_list_with_room_name_like_filter() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    for (name, bump) in [("Project Alpha", 1000), ("Project Beta", 900), ("Other", 800)] {
        let room_id = unique_id("!room");
        storage
            .upsert_room(
                &user_id,
                &device_id,
                &room_id,
                None,
                Some(list_key),
                bump,
                0,
                0,
                false,
                false,
                false,
                false,
                Some(name),
                None,
                1000,
            )
            .await
            .unwrap();
    }

    let filters = SlidingSyncFilters { room_name_like: Some("project".to_string()), ..Default::default() };
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: &device_id,
        conn_id: None,
        list_key,
        start: 0,
        end: 9,
        filters: Some(&filters),
    };
    let rooms = storage.get_rooms_for_list(query).await.expect("get_rooms_for_list with name filter");
    assert_eq!(rooms.len(), 2, "should match both 'Project' rooms");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_sliding_sync_room_is_invited_column() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");
    let now = current_timestamp_millis();

    // Insert a room with is_invited = true via upsert (uses the renamed column)
    storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            now,
            0,
            0,
            false,
            false,
            false,
            true, // invited = true
            Some("Invited Room"),
            None,
            now,
        )
        .await
        .expect("upsert_room with is_invited=true");

    let row = storage
        .get_room(&user_id, &device_id, &room_id, None)
        .await
        .expect("get_room should succeed")
        .expect("room should exist");

    assert!(row.is_invited, "is_invited should be true");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

// ── A3: bump 语义（bump_event_types 过滤）────────────────────────────────

/// Seed a `rooms` row and a `join` membership so that
/// `materialize_room_from_activity` passes its membership short-circuit and
/// can read room name/avatar metadata.
async fn seed_bump_test_room(pool: &Pool<Postgres>, room_id: &str, user_id: &str) {
    let now = current_timestamp_millis();
    sqlx::query(
        r#"INSERT INTO rooms (room_id, creator, join_rules, room_version, is_public, history_visibility, created_ts, last_activity_ts)
           VALUES ($1, '@test:example.com', 'invite', '10', false, 'joined', $2, $2)
           ON CONFLICT (room_id) DO NOTHING"#,
    )
    .bind(room_id)
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test room");

    // username must be unique (uq_users_username); derive it from the uuid-suffixed user_id.
    let username = user_id.strip_prefix('@').unwrap_or(user_id);
    sqlx::query(
        r#"INSERT INTO users (user_id, username, created_ts)
           VALUES ($1, $2, $3)
           ON CONFLICT (user_id) DO NOTHING"#,
    )
    .bind(user_id)
    .bind(username)
    .bind(now)
    .execute(pool)
    .await
    .expect("failed to create test user");

    sqlx::query(
        r#"INSERT INTO room_memberships (room_id, user_id, membership)
           VALUES ($1, $2, 'join')
           ON CONFLICT (room_id, user_id) DO NOTHING"#,
    )
    .bind(room_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("failed to create test membership");
}

/// Insert a minimal event row (only NOT NULL columns) for the bump tests.
async fn insert_bump_test_event(pool: &Pool<Postgres>, room_id: &str, user_id: &str, event_type: &str, ts: i64) {
    let event_id = format!("$bump_{}:example.com", uuid::Uuid::new_v4().simple());
    sqlx::query(
        r#"INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts)
           VALUES ($1, $2, $3, $4, $5, $6)"#,
    )
    .bind(&event_id)
    .bind(room_id)
    .bind(user_id)
    .bind(event_type)
    .bind(serde_json::json!({}))
    .bind(ts)
    .execute(pool)
    .await
    .expect("failed to insert event");
}

async fn cleanup_bump_test(
    pool: &Pool<Postgres>,
    storage: &SlidingSyncStorage,
    room_id: &str,
    user_id: &str,
    device_id: &str,
) {
    let _ = sqlx::query("DELETE FROM room_memberships WHERE room_id = $1").bind(room_id).execute(pool).await;
    let _ = sqlx::query("DELETE FROM events WHERE room_id = $1").bind(room_id).execute(pool).await;
    let _ = sqlx::query("DELETE FROM rooms WHERE room_id = $1").bind(room_id).execute(pool).await;
    let _ = sqlx::query("DELETE FROM users WHERE user_id = $1").bind(user_id).execute(pool).await;
    let _ = storage.delete_connection_data(user_id, device_id, None).await;
}

/// A3: 未显式传 `bump_event_types` 时，`m.beacon_info` 应更新房间 bump_stamp，
/// 而无关状态事件（如 `m.room.topic`）即使时间更晚也不 bump。
#[tokio::test]
async fn test_materialize_default_bump_types_include_beacon_info_not_topic() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    seed_bump_test_room(&pool, &room_id, &user_id).await;
    // 无关状态事件时间更晚（3000），默认不应 bump。
    insert_bump_test_event(&pool, &room_id, &user_id, "m.room.topic", 3000).await;
    // 默认集合中的 beacon_info 时间较早（2000）。
    insert_bump_test_event(&pool, &room_id, &user_id, "m.beacon_info", 2000).await;

    let room = storage
        .materialize_room_from_activity(&user_id, &device_id, &room_id, None, None)
        .await
        .expect("materialize should succeed")
        .expect("room should materialize");
    assert_eq!(room.bump_stamp, Some(2000), "bump_stamp should come from m.beacon_info, not m.room.topic");

    cleanup_bump_test(&pool, &storage, &room_id, &user_id, &device_id).await;
}

/// A3: 显式传入 `bump_event_types` 时应按传入集合过滤（覆盖默认集合）。
#[tokio::test]
async fn test_materialize_honors_explicit_bump_event_types() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    seed_bump_test_room(&pool, &room_id, &user_id).await;
    // 消息事件时间最晚（5000），但显式集合只允许 m.room.topic。
    insert_bump_test_event(&pool, &room_id, &user_id, "m.room.message", 5000).await;
    insert_bump_test_event(&pool, &room_id, &user_id, "m.room.topic", 3000).await;

    let explicit = ["m.room.topic".to_string()];
    let room = storage
        .materialize_room_from_activity(&user_id, &device_id, &room_id, None, Some(&explicit))
        .await
        .expect("materialize should succeed")
        .expect("room should materialize");
    assert_eq!(room.bump_stamp, Some(3000), "explicit bump_event_types should bump on m.room.topic only");

    cleanup_bump_test(&pool, &storage, &room_id, &user_id, &device_id).await;
}

/// D-15.2：`list_room_token_sync` 的**游标分支**此前在 `-p synapse-storage --lib` 口径内没有
/// 覆盖（两条既有用例都传 `from = None`；集成侧 `sliding_sync_storage_tests_migrated.rs` 有
/// 一条，但那在另一个口径里）。这里把覆盖收进 storage crate 自己的 lib 口径。
///
/// 游标是四键 keyset：`(updated_ts DESC, user_id ASC, device_id ASC, conn_id ASC)`，
/// 因此夹具特意让**前两行的 `updated_ts` 相同**，逐页（limit = 1）翻过去时才会依次走到
/// `updated_ts = $3 AND user_id > $4`（并列键分支）与 `updated_ts < $3`（跨时间戳分支）。
/// `upsert_room` 自己写 `updated_ts = now`，无法用它构造并列，故夹具用显式 INSERT。
#[tokio::test]
async fn test_list_room_token_sync_with_cursor_pages_through_both_branches() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let room_id = format!("!cursor_room_{suffix}:localhost");
    // 名字有序（a < b < c），所以并列时按 user_id ASC 的期望顺序是确定的。
    let user_a = format!("@cursor_a_{suffix}:localhost");
    let user_b = format!("@cursor_b_{suffix}:localhost");
    let user_c = format!("@cursor_c_{suffix}:localhost");

    for (user_id, updated_ts) in [(&user_a, 2_000i64), (&user_b, 2_000), (&user_c, 1_000)] {
        sqlx::query(
            "INSERT INTO sliding_sync_rooms (user_id, device_id, room_id, created_ts, updated_ts) \
             VALUES ($1, 'DEV_CURSOR', $2, $3, $3)",
        )
        .bind(user_id)
        .bind(&room_id)
        .bind(updated_ts)
        .execute(&*pool)
        .await
        .expect("fixture: inserting a sliding_sync_rooms row must succeed");
    }

    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<crate::sliding_sync::RoomTokenSyncCursor> = None;
    // 3 行 + 一个"已翻到底"的确认页。
    for page in 0..4 {
        let rows = storage
            .list_room_token_sync(&room_id, 1, cursor.as_ref())
            .await
            .expect("list_room_token_sync must succeed on both cursor branches");
        if page < 3 {
            assert_eq!(rows.len(), 1, "page {page} must return exactly one row");
            let row = &rows[0];
            seen.push(row.user_id.clone());
            cursor = Some(crate::sliding_sync::RoomTokenSyncCursor {
                room_updated_ts: row.room_updated_ts,
                user_id: row.user_id.clone(),
                device_id: row.device_id.clone(),
                conn_id: row.conn_id.clone(),
            });
        } else {
            assert!(rows.is_empty(), "the page after the last row must be empty, got {rows:?}");
        }
    }

    assert_eq!(
        seen,
        vec![user_a.clone(), user_b.clone(), user_c.clone()],
        "四键 keyset 必须按 (updated_ts DESC, user_id ASC, …) 逐行取完，不重不漏"
    );

    sqlx::query("DELETE FROM sliding_sync_rooms WHERE room_id = $1")
        .bind(&room_id)
        .execute(&*pool)
        .await
        .expect("cleanup");
}

/// `get_membership_room_ids` 此前**没有任何用例**。2026-12-03 的宏化（S2）保留了
/// `membership IN ('join','invite')`，但把它收窄成只认 `'join'` 后，全部
/// sliding_sync 用例依然全绿（变异自证见提交信息）。B6 要求**邀请态**房间也必须进入
/// 待物化集合（否则待处理邀请永远不出现），本用例钉住这条语义。
#[tokio::test]
async fn test_get_membership_room_ids_includes_invites() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let joined = unique_id("!joined");
    let invited = unique_id("!invited");
    let left = unique_id("!left");

    // 夹具先给三个房间各建一条 `join` 成员行（含 rooms/users 前置行）。
    for room in [&joined, &invited, &left] {
        seed_bump_test_room(&pool, room, &user_id).await;
    }
    // 再改写其中两个，构造 invite / leave。
    for (room, membership) in [(&invited, "invite"), (&left, "leave")] {
        sqlx::query("UPDATE room_memberships SET membership = $1 WHERE room_id = $2 AND user_id = $3")
            .bind(membership)
            .bind(room.as_str())
            .bind(user_id.as_str())
            .execute(&*pool)
            .await
            .expect("flip membership");
    }

    let mut ids = storage.get_membership_room_ids(&user_id).await.expect("membership room ids");
    ids.sort();
    let mut expected = vec![joined.clone(), invited.clone()];
    expected.sort();
    assert_eq!(ids, expected, "join + invite 必须入选，leave 必须落选");
}
