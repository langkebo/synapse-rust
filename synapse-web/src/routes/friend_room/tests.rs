use super::*;

#[test]
fn test_add_friend_request_serialization() {
    let req = AddFriendRequest { user_id: "@test:example.com".to_string(), message: Some("Hello!".to_string()) };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains("@test:example.com"));
}

#[test]
fn test_update_note_request_serialization() {
    let req = UpdateNoteRequest { note: "Best friend".to_string() };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains("Best friend"));
}

#[test]
fn test_friend_request_status_serialization() {
    let status = FriendRequestStatus::Pending;
    let json = serde_json::to_string(&status).unwrap();
    assert_eq!(json, "\"pending\"");

    let status = FriendRequestStatus::Accepted;
    let json = serde_json::to_string(&status).unwrap();
    assert_eq!(json, "\"accepted\"");
}

#[test]
fn test_friend_search_query_supports_query_alias() {
    let query: FriendSearchQuery = serde_json::from_value(serde_json::json!({
        "query": "alice",
        "limit": 5
    }))
    .unwrap();
    assert_eq!(query.q.as_deref(), Some("alice"));
    assert_eq!(query.limit, Some(5));
}

#[test]
fn test_resolve_friend_search_term_prefers_body_query_alias() {
    let query = FriendSearchQuery { q: Some("from_query".to_string()), mode: None, limit: None };
    let body = serde_json::json!({
        "query": "from_body"
    });

    assert_eq!(resolve_friend_search_term(&query, Some(&body)), Some("from_body".to_string()));
}

/// B-1: creating a friend DM must request an encrypted room.
#[test]
fn test_friend_dm_room_config_is_encrypted() {
    let config = build_friend_dm_room_config("@bob:example.com", false);
    assert_eq!(config.encryption.as_deref(), Some(crate::routes::dm::DM_ENCRYPTION_ALGORITHM));
    assert_eq!(config.invite_list, Some(vec!["@bob:example.com".to_string()]));
    assert_eq!(config.is_direct, Some(true));
}

/// B-2：非私密请求保持既有行为，不额外写 history_visibility / privacy state。
#[test]
fn test_friend_dm_room_config_public_keeps_defaults() {
    let config = build_friend_dm_room_config("@bob:example.com", false);
    assert_eq!(config.history_visibility, None);
    assert_eq!(config.initial_state, None);
}

/// B-2：`is_private: true` 必须收紧历史可见性并写 `com.hula.privacy`。
#[test]
fn test_friend_dm_room_config_private_marks_history_and_privacy() {
    let config = build_friend_dm_room_config("@bob:example.com", true);

    assert_eq!(config.history_visibility.as_deref(), Some("invited"));

    let initial_state = config.initial_state.expect("private DM must carry initial_state");
    let privacy = initial_state
        .iter()
        .find(|event| event["type"] == "com.hula.privacy")
        .expect("com.hula.privacy state must be present");
    assert_eq!(privacy["state_key"], "");
    assert_eq!(privacy["content"], serde_json::json!({"action": "block_screenshot", "is_private": true}));
}

/// B-2：请求体开了 `deny_unknown_fields`，多传字段必须报错。
#[test]
fn test_create_friend_dm_request_rejects_unknown_fields() {
    assert!(serde_json::from_str::<CreateFriendDmRequest>(r#"{"is_private":true}"#).is_ok());
    assert!(serde_json::from_str::<CreateFriendDmRequest>(r#"{}"#).is_ok());
    assert!(serde_json::from_str::<CreateFriendDmRequest>(r#"{"is_private":true,"other":1}"#).is_err());
}

/// BE-10：`limit` 必须严格落在 `1..=200`，越界返回 400 `M_INVALID_PARAM`，
/// 而不是被静默 clamp 成 1/200 —— 后者会让响应 `limit` 与请求值不一致。
#[test]
fn test_friend_list_limit_is_validated_not_clamped() {
    assert_eq!(resolve_friend_list_limit(None).unwrap(), FRIEND_LIST_DEFAULT_LIMIT);
    assert_eq!(resolve_friend_list_limit(Some(1)).unwrap(), 1);
    assert_eq!(resolve_friend_list_limit(Some(200)).unwrap(), 200);

    for out_of_range in [0usize, 201, 10_001] {
        let error = resolve_friend_list_limit(Some(out_of_range)).expect_err("out-of-range limit must be rejected");
        assert_eq!(error.kind, synapse_common::ApiErrorKind::BadRequest);
        assert_eq!(error.code, synapse_common::MatrixErrorCode::InvalidParam);
        assert!(error.message.contains(&out_of_range.to_string()), "message should mention {out_of_range}");
    }
}
