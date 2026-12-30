//! 好友条目构建 + DM 房间查询 + cursor 二分查找用例。

use super::*;

// ── build_friend_entries ─────────────────────────────────────────

#[test]
fn build_friend_entries_from_raw_data() {
    let raw = vec![json!({
        "user_id": "@alice:ex.com",
        "displayname": "Alice",
        "note": "best friend",
        "status": "normal",
        "added_at": 1690000000000_i64,
        "dm_room_id": "!dm:ex.com",
        "dm_room_active": true,
        "dm_room_state": "invite",
        "dm_room_updated_ts": 1700000000000_i64,
        "dm_room_affected_user_id": "@bob:ex.com",
        "dm_room_changed_by": "@bob:ex.com",
        "dm_room_reason": "hello"
    })];
    let profiles = HashMap::new();
    let presence_map = HashMap::new();
    let entries = FriendRoomService::build_friend_entries(raw, &profiles, &presence_map);
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e.user_id, "@alice:ex.com");
    assert_eq!(e.display_name.as_deref(), Some("Alice"));
    assert_eq!(e.note.as_deref(), Some("best friend"));
    assert_eq!(e.presence, "offline");
    assert_eq!(e.sort_letter, "A");
}

#[test]
fn build_friend_entries_profile_overrides_stale_snapshot() {
    let raw = vec![json!({"user_id": "@alice:ex.com", "displayname": "Old Snapshot"})];
    let mut profiles = HashMap::new();
    profiles.insert(
        "@alice:ex.com".to_string(),
        synapse_storage::UserProfile {
            user_id: "@alice:ex.com".to_string(),
            displayname: Some("Alice New".to_string()),
            avatar_url: Some("mxc://ex.com/new-avatar".to_string()),
            username: "alice".to_string(),
            created_ts: 0,
            updated_ts: Some(1),
        },
    );
    let entries = FriendRoomService::build_friend_entries(raw, &profiles, &HashMap::new());
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].display_name.as_deref(), Some("Alice New"));
    assert_eq!(entries[0].avatar_url.as_deref(), Some("mxc://ex.com/new-avatar"));
}

#[test]
fn build_friend_entries_keeps_custom_remark_over_profile_name() {
    let raw = vec![json!({
        "user_id": "@alice:ex.com",
        "displayname": "My Remark",
        "displayname_updated_ts": 1700000000000_i64
    })];
    let mut profiles = HashMap::new();
    profiles.insert(
        "@alice:ex.com".to_string(),
        synapse_storage::UserProfile {
            user_id: "@alice:ex.com".to_string(),
            displayname: Some("Alice Profile".to_string()),
            avatar_url: None,
            username: "alice".to_string(),
            created_ts: 0,
            updated_ts: Some(1),
        },
    );
    let entries = FriendRoomService::build_friend_entries(raw, &profiles, &HashMap::new());
    assert_eq!(entries[0].display_name.as_deref(), Some("My Remark"));
    assert_eq!(entries[0].displayname_updated_ts, Some(1700000000000));
}

#[test]
fn build_friend_entries_falls_back_to_profile() {
    let raw = vec![json!({"user_id": "@bob:ex.com"})];
    let mut profiles = HashMap::new();
    profiles.insert(
        "@bob:ex.com".to_string(),
        synapse_storage::UserProfile {
            user_id: "@bob:ex.com".to_string(),
            displayname: Some("Bob Display".to_string()),
            avatar_url: Some("mxc://ex.com/avatar".to_string()),
            username: "bob99".to_string(),
            created_ts: 0,
            updated_ts: None,
        },
    );
    let presence_map = HashMap::new();
    let entries = FriendRoomService::build_friend_entries(raw, &profiles, &presence_map);
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e.display_name.as_deref(), Some("Bob Display"));
    assert_eq!(e.avatar_url.as_deref(), Some("mxc://ex.com/avatar"));
    assert_eq!(e.username.as_deref(), Some("bob99"));
}

#[test]
fn build_friend_entries_with_presence() {
    let raw = vec![json!({"user_id": "@carol:ex.com"})];
    let profiles = HashMap::new();
    let mut presence_map = HashMap::new();
    presence_map.insert(
        "@carol:ex.com".to_string(),
        synapse_storage::presence::PresenceSnapshot {
            user_id: "@carol:ex.com".to_string(),
            presence: "online".to_string(),
            status_msg: None,
            last_active_ts: Some(1700000000000),
        },
    );
    let entries = FriendRoomService::build_friend_entries(raw, &profiles, &presence_map);
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert!(e.online);
    assert_eq!(e.presence, "online");
    assert_eq!(e.last_active_ts, Some(1700000000000));
}

#[test]
fn build_friend_entries_skips_missing_user_id() {
    let raw = vec![json!({"note": "no user_id here"})];
    let profiles = HashMap::new();
    let presence_map = HashMap::new();
    let entries = FriendRoomService::build_friend_entries(raw, &profiles, &presence_map);
    assert!(entries.is_empty());
}

#[test]
fn build_friend_entries_dm_room_active_defaults_true_when_dm_room_id_present() {
    let raw = vec![json!({"user_id": "@dave:ex.com", "dm_room_id": "!dm:ex.com"})];
    let profiles = HashMap::new();
    let presence_map = HashMap::new();
    let entries = FriendRoomService::build_friend_entries(raw, &profiles, &presence_map);
    assert!(entries[0].dm_room_active);
}

#[tokio::test]
async fn test_get_existing_dm_room_id_returns_persisted_friend_dm() {
    let Some(container) = setup_test_container().await else {
        return;
    };

    let suffix = unique_suffix();
    let alice_user_id = register_test_user(&container, &format!("friendsvc_alice_{suffix}"), "Alice").await;
    let bob_user_id = register_test_user(&container, &format!("friendsvc_bob_{suffix}"), "Bob").await;

    establish_friendship(&container, &alice_user_id, &bob_user_id).await;

    let room_id = container
        .extensions
        .friend_room_service
        .get_existing_dm_room_id(&alice_user_id, &bob_user_id)
        .await
        .expect("query existing dm room");

    assert!(room_id.is_some());
    assert!(room_id.unwrap().starts_with('!'));
}

#[tokio::test]
async fn test_get_dm_partner_for_room_returns_profile_info() {
    let Some(container) = setup_test_container().await else {
        return;
    };

    let suffix = unique_suffix();
    let alice_user_id = register_test_user(&container, &format!("friendsvc_partner_alice_{suffix}"), "Alice").await;
    let bob_user_id = register_test_user(&container, &format!("friendsvc_partner_bob_{suffix}"), "Bob").await;

    establish_friendship(&container, &alice_user_id, &bob_user_id).await;

    let room_id = container
        .extensions
        .friend_room_service
        .get_existing_dm_room_id(&alice_user_id, &bob_user_id)
        .await
        .expect("query existing dm room")
        .expect("existing dm room id");

    let partner = container
        .extensions
        .friend_room_service
        .get_dm_partner_for_room(&alice_user_id, &room_id)
        .await
        .expect("query dm partner")
        .expect("dm partner info");

    assert_eq!(partner.user_id, bob_user_id);
    assert_eq!(partner.display_name, "Bob");
}

// ── W6: resolve_cursor_start_index 二分正确性（纯函数） ──────────
//
// 验证 partition_point 二分结果与原 O(n) scan 结果一致。
// 这是 W3 review TODO 4 的关键回归测试：未来如果有人把 partition_point 改回
// position()，本测试保证 cursor 翻页位置仍正确。
#[test]
fn resolve_cursor_start_index_matches_position_scan() {
    // 构造 100 个 sort_letter A..Z 循环的 entry（alphabet sort）
    // 用 ..Default::default() 收敛：FriendListEntry 派生 Default
    let items: Vec<FriendListEntry> = (0..100)
        .map(|i| {
            let letter = (b'A' + (i % 26) as u8) as char;
            FriendListEntry {
                user_id: format!("@u{i}:test"),
                sort_letter: letter.to_string(),
                display_name: Some(format!("User {i}")),
                ..Default::default()
            }
        })
        .collect();

    // Case 1: cursor=None → 走 request.offset
    let req = FriendListRequest { offset: Some(7), from: None, ..FriendListRequest::default() };
    assert_eq!(resolve_cursor_start_index(&items, &req), 7);

    // Case 2: cursor=None + offset=None → 0
    let req = FriendListRequest { offset: None, from: None, ..FriendListRequest::default() };
    assert_eq!(resolve_cursor_start_index(&items, &req), 0);

    // Case 3: cursor=Some, 走 alphabet compare
    // cursor {sort_letter='A', display_key='User 5', user_id='@u5:test'}
    // 返回首个 > cursor 的位置。
    let cursor = FriendListCursor {
        sort_by: "alphabet".to_string(),
        sort_letter: "A".to_string(),
        display_key: "User 5".to_string(),
        online: false,
        last_active_ts: None,
        added_ts: None,
        user_id: "@u5:test".to_string(),
    };
    let req = FriendListRequest {
        offset: None,
        from: Some(cursor.clone()),
        sort_by: "alphabet".to_string(),
        ..FriendListRequest::default()
    };
    let binary_result = resolve_cursor_start_index(&items, &req);

    // O(n) 参考实现
    let linear_result = items
        .iter()
        .position(|item| {
            FriendRoomService::compare_friend_entry_to_cursor(item, &cursor, "alphabet") == Ordering::Greater
        })
        .unwrap_or(items.len());

    assert_eq!(
        binary_result, linear_result,
        "partition_point 二分结果 ({binary_result}) 必须与 O(n) scan 结果 ({linear_result}) 一致"
    );

    // Case 4: cursor 超过所有 items（sort_letter='Z' 不在 100 个 item 里）
    let cursor = FriendListCursor {
        sort_by: "alphabet".to_string(),
        sort_letter: "Z".to_string(),
        display_key: "ZZZ".to_string(),
        online: false,
        last_active_ts: None,
        added_ts: None,
        user_id: "@zzz9:test".to_string(),
    };
    let req = FriendListRequest {
        offset: None,
        from: Some(cursor),
        sort_by: "alphabet".to_string(),
        ..FriendListRequest::default()
    };
    assert_eq!(resolve_cursor_start_index(&items, &req), items.len(), "cursor 超过所有 items → total");
}
