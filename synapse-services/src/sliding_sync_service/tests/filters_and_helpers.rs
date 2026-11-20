//! required_state 匹配 / left shared users / cache key / 过滤器配置解析用例。

use super::*;

#[tokio::test]
async fn test_sliding_sync_filters_serialization() {
    let filters = SlidingSyncFilters {
        is_invite: Some(false),
        is_tombstoned: None,
        room_name_like: Some("test".to_string()),
        ..Default::default()
    };

    let json = serde_json::to_value(&filters).unwrap();

    assert!(json.get("is_invite").is_some());
    assert!(json.get("is_tombstoned").is_none());
    assert_eq!(json.get("room_name_like").unwrap().as_str().unwrap(), "test");
}

// ── required_state_matches ──────────────────────────────────────────

#[test]
fn required_state_matches_exact_type_and_key() {
    let event = make_state_event(Some("m.room.name"), Some(""));
    let required_state = vec![vec!["m.room.name".to_string(), "".to_string()]];
    assert!(SlidingSyncService::required_state_matches(&required_state, &event));
}

#[test]
fn required_state_matches_wildcard_type() {
    let event = make_state_event(Some("m.room.name"), Some(""));
    let required_state = vec![vec!["*".to_string(), "".to_string()]];
    assert!(SlidingSyncService::required_state_matches(&required_state, &event));
}

#[test]
fn required_state_matches_wildcard_state_key() {
    let event = make_state_event(Some("m.room.member"), Some("@alice:example.com"));
    let required_state = vec![vec!["m.room.member".to_string(), "*".to_string()]];
    assert!(SlidingSyncService::required_state_matches(&required_state, &event));
}

#[test]
fn required_state_matches_both_wildcards() {
    let event = make_state_event(Some("m.room.topic"), Some(""));
    let required_state = vec![vec!["*".to_string(), "*".to_string()]];
    assert!(SlidingSyncService::required_state_matches(&required_state, &event));
}

#[test]
fn required_state_rejects_wrong_type() {
    let event = make_state_event(Some("m.room.name"), Some(""));
    let required_state = vec![vec!["m.room.topic".to_string(), "".to_string()]];
    assert!(!SlidingSyncService::required_state_matches(&required_state, &event));
}

#[test]
fn required_state_rejects_wrong_state_key() {
    let event = make_state_event(Some("m.room.name"), Some(""));
    let required_state = vec![vec!["m.room.name".to_string(), "alt".to_string()]];
    assert!(!SlidingSyncService::required_state_matches(&required_state, &event));
}

#[test]
fn required_state_matches_one_of_many() {
    let event = make_state_event(Some("m.room.topic"), Some(""));
    let required_state = vec![
        vec!["m.room.name".to_string(), "".to_string()],
        vec!["m.room.topic".to_string(), "".to_string()],
        vec!["m.room.member".to_string(), "*".to_string()],
    ];
    assert!(SlidingSyncService::required_state_matches(&required_state, &event));
}

#[test]
fn required_state_handles_none_event_type() {
    let event = make_state_event(None, Some(""));
    let required_state = vec![vec!["*".to_string(), "".to_string()]];
    assert!(SlidingSyncService::required_state_matches(&required_state, &event));
}

#[test]
fn required_state_handles_none_state_key() {
    let event = make_state_event(Some("m.room.message"), None);
    let required_state = vec![vec!["m.room.message".to_string(), "*".to_string()]];
    assert!(SlidingSyncService::required_state_matches(&required_state, &event));
}

// ── compute_left_shared_users ───────────────────────────────────────

#[test]
fn compute_left_shared_users_detects_leavers() {
    let previous = vec!["@a:example.com".to_string(), "@b:example.com".to_string()];
    let current = vec!["@a:example.com".to_string()];
    let left = SlidingSyncService::compute_left_shared_users(&previous, &current);
    assert_eq!(left, vec!["@b:example.com".to_string()]);
}

#[test]
fn compute_left_shared_users_returns_empty_when_all_stay() {
    let previous = vec!["@a:example.com".to_string(), "@b:example.com".to_string()];
    let current = vec!["@a:example.com".to_string(), "@b:example.com".to_string()];
    let left = SlidingSyncService::compute_left_shared_users(&previous, &current);
    assert!(left.is_empty());
}

#[test]
fn compute_left_shared_users_new_users_ignored() {
    let previous = vec!["@a:example.com".to_string()];
    let current = vec!["@a:example.com".to_string(), "@b:example.com".to_string()];
    let left = SlidingSyncService::compute_left_shared_users(&previous, &current);
    assert!(left.is_empty());
}

#[test]
fn compute_left_shared_users_all_left() {
    let previous = vec!["@a:example.com".to_string(), "@b:example.com".to_string()];
    let current: Vec<String> = vec![];
    let left = SlidingSyncService::compute_left_shared_users(&previous, &current);
    assert_eq!(left.len(), 2);
}

#[test]
fn compute_left_shared_users_empty_previous() {
    let previous: Vec<String> = vec![];
    let current = vec!["@a:example.com".to_string()];
    let left = SlidingSyncService::compute_left_shared_users(&previous, &current);
    assert!(left.is_empty());
}

#[test]
fn compute_left_shared_users_handles_unsorted_input() {
    let previous = vec!["@c:example.com".to_string(), "@a:example.com".to_string(), "@b:example.com".to_string()];
    let current = vec!["@b:example.com".to_string(), "@c:example.com".to_string()];
    let left = SlidingSyncService::compute_left_shared_users(&previous, &current);
    assert_eq!(left, vec!["@a:example.com".to_string()]);
}

// ── list_snapshot_cache_key ─────────────────────────────────────────

#[test]
fn list_snapshot_cache_key_with_conn_id() {
    let key = SlidingSyncService::list_snapshot_cache_key("alice", "D1", Some("conn1"), "main");
    assert!(key.contains("alice"));
    assert!(key.contains("D1"));
    assert!(key.contains("conn1"));
    assert!(key.contains("main"));
}

#[test]
fn list_snapshot_cache_key_without_conn_id() {
    let key = SlidingSyncService::list_snapshot_cache_key("bob", "D2", None, "list");
    assert_eq!(key, "sliding_sync:list:bob:D2::list");
}

// ── subscription_config_from_value ──────────────────────────────────

#[test]
fn subscription_config_from_value_none_returns_default() {
    let config = SlidingSyncService::subscription_config_from_value(None);
    assert!(config.timeline_limit.is_none());
    assert!(config.required_state.is_none());
}

#[test]
fn subscription_config_from_value_parses_timeline_limit() {
    let value = serde_json::json!({"timeline_limit": 100});
    let config = SlidingSyncService::subscription_config_from_value(Some(&value));
    assert_eq!(config.timeline_limit, Some(100));
}

#[test]
fn subscription_config_from_value_parses_camel_case() {
    let value = serde_json::json!({"timelineLimit": 50});
    let config = SlidingSyncService::subscription_config_from_value(Some(&value));
    assert_eq!(config.timeline_limit, Some(50));
}

#[test]
fn subscription_config_from_value_parses_required_state() {
    let value = serde_json::json!({
        "required_state": [["m.room.name", ""], ["m.room.topic", ""]]
    });
    let config = SlidingSyncService::subscription_config_from_value(Some(&value));
    assert!(config.required_state.is_some());
    assert_eq!(config.required_state.unwrap().len(), 2);
}
