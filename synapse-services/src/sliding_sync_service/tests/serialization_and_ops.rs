//! room_to_json / build_ops / state_event 与订阅配置序列化用例。

use super::*;

#[tokio::test]
async fn test_room_to_json() {
    let _service = create_test_service();
    let room = SlidingSyncRoom {
        id: 1,
        user_id: "@alice:example.com".to_string(),
        device_id: "DEVICE123".to_string(),
        room_id: "!room:example.com".to_string(),
        conn_id: None,
        list_key: Some("main".to_string()),
        bump_stamp: Some(1234567890000),
        highlight_count: 5,
        notification_count: 10,
        is_dm: true,
        is_encrypted: true,
        is_tombstoned: false,
        is_invited: false,
        room_type: None,
        name: Some("Test Room".to_string()),
        avatar: Some("mxc://example.com/avatar".to_string()),
        timestamp: Some(1234567890000),
        created_ts: 1234567890000,
        updated_ts: 1234567890000,
    };

    let json = SlidingSyncService::room_to_json(&room);

    assert_eq!(json["room_id"], "!room:example.com");
    assert_eq!(json["name"], "Test Room");
    assert_eq!(json["highlight_count"], 5);
    assert!(json["is_dm"].as_bool().unwrap());
}

#[tokio::test]
async fn test_build_ops_empty() {
    let ops = SlidingSyncService::build_sync_ops(&[]);
    assert!(ops.is_empty());
}

#[tokio::test]
async fn test_build_ops_with_rooms() {
    let ops = SlidingSyncService::build_sync_ops(&[SlidingListRangeSnapshot {
        start: 0,
        end: 1,
        room_ids: vec!["!room1:example.com".to_string(), "!room2:example.com".to_string()],
    }]);

    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["op"], "SYNC");
}

#[tokio::test]
async fn test_build_incremental_ops_uses_insert_and_delete() {
    let _service = create_test_service();
    let previous = SlidingListWindowSnapshot {
        ranges: vec![SlidingListRangeSnapshot {
            start: 0,
            end: 1,
            room_ids: vec!["!room1:example.com".to_string(), "!room2:example.com".to_string()],
        }],
    };
    let current = vec![SlidingListRangeSnapshot {
        start: 0,
        end: 1,
        room_ids: vec!["!room0:example.com".to_string(), "!room1:example.com".to_string()],
    }];

    let ops = SlidingSyncService::build_incremental_ops(&previous, &current).unwrap();

    assert!(ops.iter().any(|op| op["op"] == "INSERT"));
    assert!(ops.iter().any(|op| op["op"] == "DELETE"));
}

// ── incremental ops edge cases ──────────────────────────────────────

#[test]
fn build_incremental_ops_different_ranges_returns_none() {
    let previous = SlidingListWindowSnapshot {
        ranges: vec![SlidingListRangeSnapshot {
            start: 0,
            end: 1,
            room_ids: vec!["!r1:ex.com".to_string(), "!r2:ex.com".to_string()],
        }],
    };
    let current = vec![SlidingListRangeSnapshot {
        start: 5,
        end: 6,
        room_ids: vec!["!r1:ex.com".to_string(), "!r2:ex.com".to_string()],
    }];
    assert!(SlidingSyncService::build_incremental_ops(&previous, &current).is_none());
}

#[test]
fn build_incremental_ops_same_rooms_no_ops() {
    let previous = SlidingListWindowSnapshot {
        ranges: vec![SlidingListRangeSnapshot {
            start: 0,
            end: 1,
            room_ids: vec!["!r1:ex.com".to_string(), "!r2:ex.com".to_string()],
        }],
    };
    let current = vec![SlidingListRangeSnapshot {
        start: 0,
        end: 1,
        room_ids: vec!["!r1:ex.com".to_string(), "!r2:ex.com".to_string()],
    }];
    let ops = SlidingSyncService::build_incremental_ops(&previous, &current).unwrap();
    assert!(ops.is_empty());
}

// ── state_event_to_json ─────────────────────────────────────────────

#[test]
fn state_event_to_json_includes_all_fields() {
    let event = make_state_event(Some("m.room.name"), Some(""));
    let json = crate::sync_helpers::state_event_to_json(&event);
    assert_eq!(json["type"], "m.room.name");
    assert_eq!(json["event_id"], "ev1");
    assert_eq!(json["room_id"], "!r:ex.com");
    assert!(json["unsigned"]["age"].is_number());
}

#[test]
fn state_event_to_json_includes_state_key() {
    let event = make_state_event(Some("m.room.member"), Some("@alice:ex.com"));
    let json = crate::sync_helpers::state_event_to_json(&event);
    assert_eq!(json["state_key"], "@alice:ex.com");
}

// ── subscription_config_from_list ────────────────────────────────────

#[test]
fn subscription_config_from_list_copies_timeline_limit_and_required_state() {
    let list_data = SlidingSyncListData {
        ranges: vec![vec![0, 9]],
        sort: vec!["by_notification_count".to_string()],
        filters: None,
        timeline_limit: Some(50),
        required_state: Some(vec![vec!["m.room.name".to_string(), "".to_string()]]),
        slow_by: None,
        bump_event_types: None,
    };
    let config = SlidingSyncService::subscription_config_from_list(&list_data);
    assert_eq!(config.timeline_limit, Some(50));
    assert!(config.required_state.is_some());
    assert_eq!(config.required_state.unwrap().len(), 1);
}

#[test]
fn subscription_config_from_list_none_fields() {
    let list_data = SlidingSyncListData {
        ranges: vec![],
        sort: vec![],
        filters: None,
        timeline_limit: None,
        required_state: None,
        slow_by: None,
        bump_event_types: None,
    };
    let config = SlidingSyncService::subscription_config_from_list(&list_data);
    assert!(config.timeline_limit.is_none());
    assert!(config.required_state.is_none());
}

// ── build_sync_ops empty range ────────────────────────────────────────

#[test]
fn build_sync_ops_filters_out_empty_range() {
    let ops = SlidingSyncService::build_sync_ops(&[
        SlidingListRangeSnapshot { start: 0, end: 1, room_ids: vec![] },
        SlidingListRangeSnapshot { start: 5, end: 6, room_ids: vec!["!r1:ex.com".to_string()] },
    ]);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["op"], "SYNC");
    assert_eq!(ops[0]["range"][0], 5);
}

// ── build_incremental_ops edge cases ──────────────────────────────────

#[test]
fn build_incremental_ops_current_shorter_deletes_trailing() {
    let previous = SlidingListWindowSnapshot {
        ranges: vec![SlidingListRangeSnapshot {
            start: 0,
            end: 1,
            room_ids: vec!["!r1:ex.com".to_string(), "!r2:ex.com".to_string()],
        }],
    };
    let current = vec![SlidingListRangeSnapshot { start: 0, end: 1, room_ids: vec!["!r1:ex.com".to_string()] }];
    let ops = SlidingSyncService::build_incremental_ops(&previous, &current).unwrap();
    assert!(ops.iter().any(|op| op["op"] == "DELETE"));
    assert_eq!(ops.iter().filter(|op| op["op"] == "DELETE").count(), 1);
}

#[test]
fn build_incremental_ops_current_longer_inserts_new() {
    let previous = SlidingListWindowSnapshot {
        ranges: vec![SlidingListRangeSnapshot { start: 0, end: 1, room_ids: vec!["!r1:ex.com".to_string()] }],
    };
    let current = vec![SlidingListRangeSnapshot {
        start: 0,
        end: 1,
        room_ids: vec!["!r1:ex.com".to_string(), "!r2:ex.com".to_string()],
    }];
    let ops = SlidingSyncService::build_incremental_ops(&previous, &current).unwrap();
    assert!(ops.iter().any(|op| op["op"] == "INSERT"));
    assert!(ops.iter().any(|op| op["room_id"] == "!r2:ex.com"));
}

#[test]
fn build_incremental_ops_swap_room() {
    let previous = SlidingListWindowSnapshot {
        ranges: vec![SlidingListRangeSnapshot {
            start: 0,
            end: 1,
            room_ids: vec!["!r1:ex.com".to_string(), "!r2:ex.com".to_string()],
        }],
    };
    let current = vec![SlidingListRangeSnapshot {
        start: 0,
        end: 1,
        room_ids: vec!["!r3:ex.com".to_string(), "!r2:ex.com".to_string()],
    }];
    let ops = SlidingSyncService::build_incremental_ops(&previous, &current).unwrap();
    assert!(ops.iter().any(|op| op["op"] == "INSERT"));
    assert!(ops.iter().any(|op| op["op"] == "DELETE"));
}

#[test]
fn build_incremental_ops_multi_range_returns_none() {
    let previous = SlidingListWindowSnapshot {
        ranges: vec![
            SlidingListRangeSnapshot { start: 0, end: 1, room_ids: vec!["!r1:ex.com".to_string()] },
            SlidingListRangeSnapshot { start: 2, end: 3, room_ids: vec!["!r2:ex.com".to_string()] },
        ],
    };
    let current = vec![SlidingListRangeSnapshot { start: 0, end: 1, room_ids: vec!["!r1:ex.com".to_string()] }];
    assert!(SlidingSyncService::build_incremental_ops(&previous, &current).is_none());
}

// ── room_to_json edge cases ───────────────────────────────────────────

#[test]
fn room_to_json_none_name_and_avatar() {
    let room = SlidingSyncRoom {
        id: 1,
        user_id: "@a:ex.com".to_string(),
        device_id: "D1".to_string(),
        room_id: "!r:ex.com".to_string(),
        conn_id: None,
        list_key: None,
        bump_stamp: Some(0),
        highlight_count: 0,
        notification_count: 0,
        is_dm: false,
        is_encrypted: false,
        is_tombstoned: false,
        is_invited: false,
        room_type: None,
        name: None,
        avatar: None,
        timestamp: Some(0),
        created_ts: 0,
        updated_ts: 0,
    };
    let json = SlidingSyncService::room_to_json(&room);
    assert_eq!(json["name"], serde_json::Value::Null);
    assert_eq!(json["avatar"], serde_json::Value::Null);
}

// ── state_event_to_json edge cases ────────────────────────────────────

#[test]
fn state_event_to_json_none_event_type_defaults_to_message() {
    let event = make_state_event(None, Some(""));
    let json = crate::sync_helpers::state_event_to_json(&event);
    assert_eq!(json["type"], "m.room.message");
}

#[test]
fn state_event_to_json_none_state_key_no_field() {
    let event = make_state_event(Some("m.room.name"), None);
    let json = crate::sync_helpers::state_event_to_json(&event);
    assert!(json.get("state_key").is_none());
}
