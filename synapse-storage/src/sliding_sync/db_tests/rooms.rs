//! sliding sync room 行 upsert / 分页 / 计数 / 删除 / 通知计数用例。

use super::*;

#[tokio::test]
async fn test_upsert_room_insert_and_update() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    let room = storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            1000,
            1,
            5,
            false,
            false,
            false,
            false,
            Some("First"),
            None,
            1000,
        )
        .await
        .expect("upsert_room should insert");
    assert_eq!(room.room_id, room_id);
    assert_eq!(room.bump_stamp, Some(1000));
    assert_eq!(room.highlight_count, 1);

    // Update with higher bump stamp; bump_stamp uses GREATEST so it should not decrease
    let updated = storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            500,
            2,
            8,
            true,
            true,
            false,
            false,
            Some("Second"),
            Some("avatar"),
            2000,
        )
        .await
        .expect("upsert_room should update");
    assert_eq!(updated.id, room.id, "upsert should keep the same id");
    assert_eq!(updated.bump_stamp, Some(1000), "bump_stamp uses GREATEST so should remain 1000");
    assert_eq!(updated.highlight_count, 2);
    assert_eq!(updated.name.as_deref(), Some("Second"));
    assert_eq!(updated.avatar.as_deref(), Some("avatar"));
    assert!(updated.is_dm);
    assert!(updated.is_encrypted);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_get_room_returns_none_when_absent() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    let result = storage.get_room(&user_id, &device_id, &room_id, None).await.expect("get_room should succeed");
    assert!(result.is_none());
}

#[tokio::test]
async fn test_get_room_returns_inserted_room() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            1000,
            0,
            0,
            false,
            false,
            false,
            false,
            Some("My Room"),
            None,
            1000,
        )
        .await
        .unwrap();

    let fetched = storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap();
    assert!(fetched.is_some());
    assert_eq!(fetched.unwrap().name.as_deref(), Some("My Room"));

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_get_rooms_for_list_pagination() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    // Insert 3 rooms with descending bump stamps
    for i in 0..3 {
        let room_id = unique_id("!room");
        storage
            .upsert_room(
                &user_id,
                &device_id,
                &room_id,
                None,
                Some(list_key),
                1000 - i as i64,
                0,
                0,
                false,
                false,
                false,
                false,
                None,
                None,
                1000,
            )
            .await
            .unwrap();
    }

    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: &device_id,
        conn_id: None,
        list_key,
        start: 0,
        end: 1,
        filters: None,
    };
    let rooms = storage.get_rooms_for_list(query).await.expect("get_rooms_for_list should succeed");
    assert_eq!(rooms.len(), 2, "should return start..end inclusive (2 rooms)");

    // With offset
    let query = SlidingSyncListQuery {
        user_id: &user_id,
        device_id: &device_id,
        conn_id: None,
        list_key,
        start: 2,
        end: 2,
        filters: None,
    };
    let rooms = storage.get_rooms_for_list(query).await.expect("get_rooms_for_list with offset should succeed");
    assert_eq!(rooms.len(), 1, "should return only the 3rd room");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

/// PERF-08: `range` is a positional window, so the ordering has to be total.
/// `bump_stamp` alone is not unique — equal stamps used to leave the order between
/// pages undefined, which can duplicate or drop a room at a page boundary.
#[tokio::test]
async fn test_get_rooms_for_list_ties_break_on_room_id() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    // Inserted largest-to-smallest: without a tiebreaker the returned order falls back
    // to whatever the scan produced, so this pins the break explicitly.
    let room_ids: Vec<String> = (0..3).map(|index| format!("!tie{index}:localhost")).collect();
    for room_id in room_ids.iter().rev() {
        storage
            .upsert_room(
                &user_id,
                &device_id,
                room_id,
                None,
                Some(list_key),
                2000,
                0,
                0,
                false,
                false,
                false,
                false,
                None,
                None,
                2000,
            )
            .await
            .unwrap();
    }

    let mut paged = Vec::new();
    for position in 0..3u32 {
        let rooms = storage
            .get_rooms_for_list(SlidingSyncListQuery {
                user_id: &user_id,
                device_id: &device_id,
                conn_id: None,
                list_key,
                start: position,
                end: position,
                filters: None,
            })
            .await
            .expect("single-position page should succeed");
        assert_eq!(rooms.len(), 1, "each position must resolve to exactly one room");
        paged.push(rooms[0].room_id.clone());
    }

    assert_eq!(paged, room_ids, "equal bump_stamp rows must page in room_id order");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_count_rooms_for_list() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    let count_before = storage.count_rooms_for_list(&user_id, &device_id, None, list_key, None).await.unwrap();
    assert_eq!(count_before, 0);

    for i in 0..3 {
        let room_id = unique_id("!room");
        storage
            .upsert_room(
                &user_id,
                &device_id,
                &room_id,
                None,
                Some(list_key),
                1000 - i,
                0,
                0,
                false,
                false,
                false,
                false,
                None,
                None,
                1000,
            )
            .await
            .unwrap();
    }

    let count_after = storage.count_rooms_for_list(&user_id, &device_id, None, list_key, None).await.unwrap();
    assert_eq!(count_after, 3);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_count_rooms_for_list_with_filters() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let list_key = "main";

    // Two DM rooms, one non-DM
    for (is_dm, bump) in [(true, 1000), (true, 900), (false, 800)] {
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
                is_dm,
                false,
                false,
                false,
                None,
                None,
                1000,
            )
            .await
            .unwrap();
    }

    let filters = SlidingSyncFilters { is_dm: Some(true), ..Default::default() };
    let count = storage.count_rooms_for_list(&user_id, &device_id, None, list_key, Some(&filters)).await.unwrap();
    assert_eq!(count, 2);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_delete_room_removes_room() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            1000,
            0,
            0,
            false,
            false,
            false,
            false,
            None,
            None,
            1000,
        )
        .await
        .unwrap();
    assert!(storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap().is_some());

    storage.delete_room(&user_id, &device_id, &room_id, None).await.expect("delete_room should succeed");
    assert!(storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap().is_none());
}

#[tokio::test]
async fn test_update_notification_counts() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            1000,
            0,
            0,
            false,
            false,
            false,
            false,
            None,
            None,
            1000,
        )
        .await
        .unwrap();

    storage
        .update_notification_counts(&user_id, &device_id, &room_id, None, 7, 42)
        .await
        .expect("update_notification_counts should succeed");

    let room = storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.highlight_count, 7);
    assert_eq!(room.notification_count, 42);

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}

#[tokio::test]
async fn test_bump_room_does_not_decrease() {
    let (_isolated, pool) = test_pool().await;
    let storage = SlidingSyncStorage::new(pool.clone());
    let user_id = unique_id("@user");
    let device_id = unique_id("DEV");
    let room_id = unique_id("!room");

    storage
        .upsert_room(
            &user_id,
            &device_id,
            &room_id,
            None,
            Some("main"),
            1000,
            0,
            0,
            false,
            false,
            false,
            false,
            None,
            None,
            1000,
        )
        .await
        .unwrap();

    // Lower bump should not decrease (uses GREATEST)
    storage.bump_room(&user_id, &device_id, &room_id, None, 500).await.expect("bump_room lower");
    let room = storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.bump_stamp, Some(1000), "bump_room should not decrease bump_stamp");

    // Higher bump should increase
    storage.bump_room(&user_id, &device_id, &room_id, None, 2000).await.expect("bump_room higher");
    let room = storage.get_room(&user_id, &device_id, &room_id, None).await.unwrap().unwrap();
    assert_eq!(room.bump_stamp, Some(2000), "bump_room should increase bump_stamp");

    storage.delete_connection_data(&user_id, &device_id, None).await.expect("cleanup");
}
