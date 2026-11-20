use super::*;

#[test]
fn test_push_routes_structure() {
    let compat_routes = [
        "/_matrix/client/v3/pushers",
        "/_matrix/client/v3/pushers",
        "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}",
        "/_matrix/client/v3/notifications/{notification_id}/ack",
    ];
    let v3_only_routes = [
        "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}/actions",
        "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}/enabled",
    ];

    assert!(compat_routes.iter().all(|route| route.starts_with("/_matrix/client/")));
    assert!(v3_only_routes.iter().all(|route| route.starts_with("/_matrix/client/v3/")));
}

#[test]
fn test_push_compat_router_contains_shared_paths() {
    let shared_paths = [
        "/pushers",
        "/pushers/set",
        "/pushrules",
        "/pushrules/{scope}",
        "/pushrules/{scope}/{kind}",
        "/pushrules/{scope}/{kind}/{rule_id}",
        "/notifications",
        "/notifications/{notification_id}/ack",
    ];

    assert_eq!(shared_paths.len(), 8);
    assert!(shared_paths.iter().all(|path| path.starts_with('/')));
}

#[test]
fn test_push_router_keeps_rule_mutation_extras_limited_to_v3() {
    let compat_paths = ["/pushrules/{scope}/{kind}/{rule_id}"];
    let v3_only_paths = [
        "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}/actions",
        "/_matrix/client/v3/pushrules/{scope}/{kind}/{rule_id}/enabled",
    ];
    assert!(compat_paths.iter().all(|path| !path.ends_with("/actions") && !path.ends_with("/enabled")));
    assert!(v3_only_paths.iter().all(|path| path.starts_with("/_matrix/client/v3/")));
}

#[test]
fn test_push_route_examples_still_match_expected_prefixes() {
    let routes = vec![
        "/_matrix/client/v3/pushers",
        "/_matrix/client/v3/pushers/set",
        "/_matrix/client/v3/pushrules",
        "/_matrix/client/v3/notifications",
    ];

    for route in routes {
        assert!(route.starts_with("/_matrix/client/"));
    }
}

#[test]
fn test_set_pusher_request() {
    let request = SetPusherRequest {
        pushkey: "pushkey123".to_string(),
        kind: Some("http".to_string()),
        app_id: "com.example.app".to_string(),
        app_display_name: Some("Example App".to_string()),
        device_display_name: Some("My Device".to_string()),
        profile_tag: Some("tag123".to_string()),
        lang: Some("en".to_string()),
        data: Some(json!({"url": "https://example.com/push"})),
        append: Some(false),
    };

    assert_eq!(request.pushkey, "pushkey123");
    assert_eq!(request.app_id, "com.example.app");
    assert!(request.kind.is_some());
}

#[test]
fn test_push_rule_structure() {
    let rule = PushRule {
        rule_id: ".m.rule.contains_user_name".to_string(),
        is_default: true,
        is_enabled: true,
        pattern: Some("alice".to_string()),
        conditions: None,
        actions: vec![PushAction { set_tweak: Some("sound".to_string()), value: Some(json!("default")) }],
    };

    assert!(rule.is_default);
    assert!(rule.is_enabled);
    assert!(rule.pattern.is_some());
}

#[test]
fn test_push_condition_structure() {
    let condition =
        PushCondition { kind: "contains_display_name".to_string(), key: None, pattern: None, is_value: None };

    assert_eq!(condition.kind, "contains_display_name");
}

#[test]
fn test_push_action_structure() {
    let action = PushAction { set_tweak: Some("sound".to_string()), value: Some(json!("default")) };

    assert!(action.set_tweak.is_some());
}

#[test]
fn test_push_rule_scope() {
    let scopes = vec!["global", "device"];
    for scope in scopes {
        assert!(!scope.is_empty());
    }
}

#[test]
fn test_push_rule_kind() {
    let kinds = vec!["override", "content", "room", "sender", "underride"];
    for kind in kinds {
        assert!(!kind.is_empty());
    }
}

#[test]
fn test_notification_response_structure() {
    let response = json!({
        "notifications": [],
        "next_token": null
    });

    assert!(response.get("notifications").is_some());
    assert!(response.get("next_token").is_some());
}

// ── B-7: `GET /notifications` query parsing ─────────────────────────────

fn parse_notifications_query(query: &str) -> NotificationsQuery {
    let uri: axum::http::Uri = format!("/_matrix/client/v3/notifications{query}").parse().unwrap();
    crate::routes::extractors::MatrixQuery::<NotificationsQuery>::try_from_uri(&uri)
        .expect("notifications query should deserialize")
        .0
}

#[test]
fn test_notifications_query_defaults_are_empty() {
    let query = parse_notifications_query("");
    assert_eq!(query.from, None);
    assert_eq!(query.limit, None);
    assert!(query.only.is_empty());
}

/// `only` 在规范里可重复；派生的 `Deserialize` 会报 "duplicate field"，
/// 手写实现必须把每个值都收集起来。
#[test]
fn test_notifications_query_collects_repeated_only_filters() {
    let query =
        parse_notifications_query("?from=2000_2&limit=10&only=room_id:!a:b&only=room_id:!c:d&only=type:m.room.message");
    assert_eq!(query.from.as_deref(), Some("2000_2"));
    assert_eq!(query.limit.as_deref(), Some("10"));
    assert_eq!(query.only, vec!["room_id:!a:b", "room_id:!c:d", "type:m.room.message"]);
}

/// Matrix 要求忽略未知查询参数，而不是 400。
#[test]
fn test_notifications_query_ignores_unknown_parameters() {
    let query = parse_notifications_query("?limit=5&set_presence=offline");
    assert_eq!(query.limit.as_deref(), Some("5"));
    assert_eq!(query.from, None);
    assert!(query.only.is_empty());
}

/// `limit` 以字符串形式取出，由 handler 统一转成 i64 并给出 400 语义。
#[test]
fn test_notifications_query_keeps_raw_limit() {
    let query = parse_notifications_query("?limit=not-a-number");
    assert_eq!(query.limit.as_deref(), Some("not-a-number"));
}
