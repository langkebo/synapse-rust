//! 纯函数用例：sort letter / display key / 比较器 / cursor 比较 / direct room snapshot。

use super::*;

#[test]
fn test_is_remote_user() {}

#[test]
fn test_sort_letter_for_ascii_name() {
    assert_eq!(crate::friend_room_service::sort_letter_for("alice"), "A");
}

#[test]
fn test_sort_letter_for_non_ascii_name() {
    assert_eq!(crate::friend_room_service::sort_letter_for("张三"), "#");
}

// ── friend_display_key ──────────────────────────────────────────

#[test]
fn friend_display_key_prefers_display_name() {
    let entry = make_entry(Some("Alice"), Some("alice99"), "@alice:example.com");
    assert_eq!(FriendRoomService::friend_display_key(&entry), "Alice");
}

#[test]
fn friend_display_key_falls_back_to_username() {
    let entry = make_entry(None, Some("bob_cat"), "@bob:example.com");
    assert_eq!(FriendRoomService::friend_display_key(&entry), "bob_cat");
}

#[test]
fn friend_display_key_falls_back_to_user_id() {
    let entry = make_entry(None, None, "@carol:example.com");
    assert_eq!(FriendRoomService::friend_display_key(&entry), "@carol:example.com");
}

#[test]
fn friend_display_key_with_empty_strings() {
    let entry = FriendListEntry {
        display_name: Some("".to_string()),
        username: Some("".to_string()),
        ..make_entry(None, None, "@dave:example.com")
    };
    // "" is Some("") so should be returned
    assert_eq!(FriendRoomService::friend_display_key(&entry), "");
}

// ── compare_friend_entries ───────────────────────────────────────

#[test]
fn compare_friend_entries_activity_online_first() {
    let online = FriendListEntry { online: true, last_active_ts: Some(1000), ..make_entry(None, None, "@a:ex.com") };
    let offline = FriendListEntry { online: false, last_active_ts: Some(2000), ..make_entry(None, None, "@b:ex.com") };
    assert_eq!(FriendRoomService::compare_friend_entries(&online, &offline, "activity"), Ordering::Less);
    // online < offline means online comes first
}

#[test]
fn compare_friend_entries_activity_by_last_active() {
    let recent = FriendListEntry {
        online: true,
        last_active_ts: Some(2000),
        added_ts: None,
        ..make_entry(None, None, "@a:ex.com")
    };
    let older = FriendListEntry {
        online: true,
        last_active_ts: Some(1000),
        added_ts: None,
        ..make_entry(None, None, "@b:ex.com")
    };
    assert_eq!(FriendRoomService::compare_friend_entries(&recent, &older, "activity"), Ordering::Less);
}

#[test]
fn compare_friend_entries_recent_by_added_ts() {
    let newer = FriendListEntry { added_ts: Some(2000), last_active_ts: None, ..make_entry(None, None, "@a:ex.com") };
    let older = FriendListEntry { added_ts: Some(1000), last_active_ts: None, ..make_entry(None, None, "@b:ex.com") };
    assert_eq!(FriendRoomService::compare_friend_entries(&newer, &older, "recent"), Ordering::Less);
}

#[test]
fn compare_friend_entries_alphabet_by_sort_letter() {
    let a = FriendListEntry {
        sort_letter: "A".into(),
        display_name: Some("Alice".into()),
        ..make_entry(None, None, "@a:ex.com")
    };
    let b = FriendListEntry {
        sort_letter: "B".into(),
        display_name: Some("Bob".into()),
        ..make_entry(None, None, "@b:ex.com")
    };
    assert_eq!(FriendRoomService::compare_friend_entries(&a, &b, "alphabet"), Ordering::Less);
}

#[test]
fn compare_friend_entries_alphabet_same_letter_falls_back_to_display_key() {
    let a = FriendListEntry {
        sort_letter: "A".into(),
        display_name: Some("Alice".into()),
        ..make_entry(None, None, "@a:ex.com")
    };
    let b = FriendListEntry {
        sort_letter: "A".into(),
        display_name: Some("Bob".into()),
        ..make_entry(None, None, "@b:ex.com")
    };
    assert_eq!(FriendRoomService::compare_friend_entries(&a, &b, "alphabet"), Ordering::Less);
}

#[test]
fn compare_friend_entries_alphabet_same_falls_back_to_user_id() {
    let a = FriendListEntry {
        sort_letter: "A".into(),
        display_name: Some("Same".into()),
        user_id: "@a:ex.com".into(),
        ..make_entry(None, None, "@a:ex.com")
    };
    let b = FriendListEntry {
        sort_letter: "A".into(),
        display_name: Some("Same".into()),
        user_id: "@b:ex.com".into(),
        ..make_entry(None, None, "@b:ex.com")
    };
    assert_eq!(FriendRoomService::compare_friend_entries(&a, &b, "alphabet"), Ordering::Less);
}

#[test]
fn compare_friend_entries_unknown_sort_defaults_to_alphabet() {
    let a = FriendListEntry {
        sort_letter: "A".into(),
        display_name: Some("Alice".into()),
        ..make_entry(None, None, "@a:ex.com")
    };
    let b = FriendListEntry {
        sort_letter: "Z".into(),
        display_name: Some("Zoe".into()),
        ..make_entry(None, None, "@z:ex.com")
    };
    assert_eq!(FriendRoomService::compare_friend_entries(&a, &b, "unknown"), Ordering::Less);
}

// ── sort_friend_entries ──────────────────────────────────────────

#[test]
fn sort_friend_entries_by_alphabet() {
    let b = FriendListEntry {
        sort_letter: "B".into(),
        display_name: Some("Bob".into()),
        ..make_entry(None, None, "@b:ex.com")
    };
    let a = FriendListEntry {
        sort_letter: "A".into(),
        display_name: Some("Alice".into()),
        ..make_entry(None, None, "@a:ex.com")
    };
    let mut items = vec![b.clone(), a.clone()];
    FriendRoomService::sort_friend_entries(&mut items, "alphabet");
    assert_eq!(items[0].user_id, a.user_id);
    assert_eq!(items[1].user_id, b.user_id);
}

// ── cursor_from_friend_entry ─────────────────────────────────────

#[test]
fn cursor_from_friend_entry_captures_all_fields() {
    let entry = FriendListEntry {
        sort_letter: "C".into(),
        display_name: Some("Carol".into()),
        online: true,
        last_active_ts: Some(1700000000000),
        added_ts: Some(1690000000000),
        user_id: "@carol:ex.com".into(),
        ..make_entry(None, None, "@carol:ex.com")
    };
    let cursor = FriendRoomService::cursor_from_friend_entry(&entry, "activity");
    assert_eq!(cursor.sort_by, "activity");
    assert_eq!(cursor.sort_letter, "C");
    assert_eq!(cursor.display_key, "Carol");
    assert!(cursor.online);
    assert_eq!(cursor.last_active_ts, Some(1700000000000));
    assert_eq!(cursor.added_ts, Some(1690000000000));
    assert_eq!(cursor.user_id, "@carol:ex.com");
}

// ── compare_friend_entry_to_cursor ───────────────────────────────

#[test]
fn compare_entry_to_cursor_activity() {
    let entry = FriendListEntry { online: false, last_active_ts: Some(1000), ..make_entry(None, None, "@b:ex.com") };
    let cursor = FriendListCursor {
        sort_by: "activity".into(),
        sort_letter: "".into(),
        display_key: "".into(),
        online: true,
        last_active_ts: Some(2000),
        added_ts: None,
        user_id: "@a:ex.com".into(),
    };
    // cursor.online(true) > item.online(false) → cursor > item → item after cursor
    assert_eq!(FriendRoomService::compare_friend_entry_to_cursor(&entry, &cursor, "activity"), Ordering::Greater);
}

#[test]
fn compare_entry_to_cursor_recent() {
    let entry = FriendListEntry { added_ts: Some(1000), last_active_ts: None, ..make_entry(None, None, "@b:ex.com") };
    let cursor = FriendListCursor {
        sort_by: "recent".into(),
        sort_letter: "".into(),
        display_key: "".into(),
        online: false,
        last_active_ts: None,
        added_ts: Some(2000),
        user_id: "@a:ex.com".into(),
    };
    // cursor (2000) > item (1000) → item after cursor
    assert_eq!(FriendRoomService::compare_friend_entry_to_cursor(&entry, &cursor, "recent"), Ordering::Greater);
}

#[test]
fn compare_entry_to_cursor_alphabet() {
    let entry = FriendListEntry {
        sort_letter: "B".into(),
        display_name: Some("Bob".into()),
        user_id: "@b:ex.com".into(),
        ..make_entry(None, None, "@b:ex.com")
    };
    let cursor = FriendListCursor {
        sort_by: "alphabet".into(),
        sort_letter: "A".into(),
        display_key: "Alice".into(),
        online: false,
        last_active_ts: None,
        added_ts: None,
        user_id: "@a:ex.com".into(),
    };
    assert_eq!(FriendRoomService::compare_friend_entry_to_cursor(&entry, &cursor, "alphabet"), Ordering::Greater);
}

#[test]
fn compare_entry_to_cursor_same_letter_falls_back_to_display_key() {
    let entry = FriendListEntry {
        sort_letter: "A".into(),
        display_name: Some("Bob".into()),
        user_id: "@b:ex.com".into(),
        ..make_entry(None, None, "@b:ex.com")
    };
    let cursor = FriendListCursor {
        sort_by: "alphabet".into(),
        sort_letter: "A".into(),
        display_key: "Alice".into(),
        online: false,
        last_active_ts: None,
        added_ts: None,
        user_id: "@a:ex.com".into(),
    };
    assert_eq!(FriendRoomService::compare_friend_entry_to_cursor(&entry, &cursor, "alphabet"), Ordering::Greater);
}

// ── build_direct_room_snapshot ────────────────────────────────────

#[test]
fn build_direct_room_snapshot_with_users() {
    let direct_map =
        serde_json::from_str::<Map<String, Value>>(r#"{"@alice:ex.com":["!room1:ex.com","!room2:ex.com"]}"#).unwrap();
    let snapshot = FriendRoomService::build_direct_room_snapshot(direct_map, "!room1:ex.com");
    assert!(snapshot.is_direct);
    assert_eq!(snapshot.users, vec!["@alice:ex.com"]);
}

#[test]
fn build_direct_room_snapshot_empty() {
    let direct_map: Map<String, Value> = Map::new();
    let snapshot = FriendRoomService::build_direct_room_snapshot(direct_map, "!room1:ex.com");
    assert!(!snapshot.is_direct);
    assert!(snapshot.users.is_empty());
}

#[test]
fn build_direct_room_snapshot_room_not_in_map() {
    let direct_map = serde_json::from_str::<Map<String, Value>>(r#"{"@alice:ex.com":["!other:ex.com"]}"#).unwrap();
    let snapshot = FriendRoomService::build_direct_room_snapshot(direct_map, "!room1:ex.com");
    assert!(!snapshot.is_direct);
    assert!(snapshot.users.is_empty());
}

// ── collect_dm_room_ids（B20） ────────────────────────────────────

fn link(other: &str, room: &str) -> synapse_storage::friend_room::DirectRoomFallbackLink {
    synapse_storage::friend_room::DirectRoomFallbackLink { other_user_id: other.into(), room_id: room.into() }
}

#[test]
fn collect_dm_room_ids_merges_persisted_and_all_fallback_rooms() {
    // 持久化视图只记一个房间；回退查询还能发现同一 peer 的其它 DM 房间（B20）。
    let ids = crate::friend_room_service::direct_rooms::collect_dm_room_ids(
        Some("!persisted:ex.com".into()),
        vec![
            link("@peer:ex.com", "!dm2:ex.com"),
            link("@other:ex.com", "!unrelated:ex.com"),
            link("@peer:ex.com", "!dm3:ex.com"),
        ],
        "@peer:ex.com",
    );
    assert_eq!(ids, vec!["!dm2:ex.com", "!dm3:ex.com", "!persisted:ex.com"]);
}

#[test]
fn collect_dm_room_ids_dedups_room_present_in_both_sources() {
    let ids = crate::friend_room_service::direct_rooms::collect_dm_room_ids(
        Some("!dm1:ex.com".into()),
        vec![link("@peer:ex.com", "!dm1:ex.com")],
        "@peer:ex.com",
    );
    assert_eq!(ids, vec!["!dm1:ex.com"]);
}

#[test]
fn collect_dm_room_ids_empty_when_no_room_matches() {
    let ids = crate::friend_room_service::direct_rooms::collect_dm_room_ids(
        None,
        vec![link("@other:ex.com", "!x:ex.com")],
        "@peer:ex.com",
    );
    assert!(ids.is_empty());
}
