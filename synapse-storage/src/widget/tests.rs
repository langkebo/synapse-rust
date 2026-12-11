use super::*;

#[test]
fn test_create_widget_params() {
    let params = CreateWidgetParams {
        widget_id: "widget_123".to_string(),
        room_id: "!room:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        widget_type: "customwidget".to_string(),
        url: "https://example.com/widget".to_string(),
        name: "My Widget".to_string(),
        data: serde_json::json!({"key": "value"}),
    };

    assert_eq!(params.widget_id, "widget_123");
    assert_eq!(params.widget_type, "customwidget");
}

#[test]
fn test_widget_struct() {
    let widget = Widget {
        id: 1,
        widget_id: "widget_123".to_string(),
        room_id: "!room:example.com".to_string(),
        user_id: "@user:example.com".to_string(),
        widget_type: "customwidget".to_string(),
        url: "https://example.com/widget".to_string(),
        name: "My Widget".to_string(),
        data: serde_json::json!({}),
        created_ts: 1234567890000,
        updated_ts: None,
        is_active: true,
    };

    assert_eq!(widget.widget_id, "widget_123");
    assert!(widget.is_active);
}

#[test]
fn test_widget_permission_struct() {
    let permission = WidgetPermission {
        id: 1,
        widget_id: "widget_123".to_string(),
        user_id: "@user:example.com".to_string(),
        permissions: serde_json::json!(["read", "write"]),
        created_ts: 1234567890000,
        updated_ts: None,
    };

    assert_eq!(permission.widget_id, "widget_123");
    assert!(permission.permissions.is_array());
}

#[test]
fn test_widget_session_struct() {
    let session = WidgetSession {
        id: 1,
        session_id: "session_123".to_string(),
        widget_id: "widget_123".to_string(),
        user_id: "@user:example.com".to_string(),
        device_id: Some("DEVICE123".to_string()),
        created_ts: 1234567890000,
        last_active_ts: Some(1234567890000),
        expires_at: Some(1234571490000),
        is_active: true,
    };

    assert_eq!(session.session_id, "session_123");
    assert!(session.is_active);
}
