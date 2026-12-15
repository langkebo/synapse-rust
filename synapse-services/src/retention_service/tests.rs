//! RetentionService 无数据库单元测试。

use super::*;

fn is_protected_event_type(event_type: &str) -> bool {
    matches!(event_type, "m.room.create" | "m.room.power_levels" | "m.room.join_rules" | "m.room.history_visibility")
}

#[test]
fn test_is_protected_event_type_create() {
    assert!(is_protected_event_type("m.room.create"));
}

#[test]
fn test_is_protected_event_type_power_levels() {
    assert!(is_protected_event_type("m.room.power_levels"));
}

#[test]
fn test_is_protected_event_type_join_rules() {
    assert!(is_protected_event_type("m.room.join_rules"));
}

#[test]
fn test_is_protected_event_type_history_visibility() {
    assert!(is_protected_event_type("m.room.history_visibility"));
}

#[test]
fn test_is_not_protected_event_type_message() {
    assert!(!is_protected_event_type("m.room.message"));
}

#[test]
fn test_is_not_protected_event_type_member() {
    assert!(!is_protected_event_type("m.room.member"));
}

#[test]
fn test_create_room_retention_policy_request() {
    let request = synapse_storage::retention::CreateRoomRetentionPolicyRequest {
        room_id: "!room:example.com".to_string(),
        max_lifetime: Some(86_400_000),
        min_lifetime: Some(0),
        is_expire_on_clients: Some(true),
    };
    assert_eq!(request.room_id, "!room:example.com");
    assert_eq!(request.max_lifetime, Some(86_400_000));
}

#[test]
fn test_update_room_retention_policy_request() {
    let request = synapse_storage::retention::UpdateRoomRetentionPolicyRequest {
        max_lifetime: Some(172800000),
        min_lifetime: None,
        is_expire_on_clients: Some(false),
    };
    assert_eq!(request.max_lifetime, Some(172800000));
    assert!(request.min_lifetime.is_none());
}

#[test]
fn test_update_room_retention_policy_request_default() {
    let request = synapse_storage::retention::UpdateRoomRetentionPolicyRequest::default();
    assert!(request.max_lifetime.is_none());
    assert!(request.min_lifetime.is_none());
    assert!(request.is_expire_on_clients.is_none());
}

#[test]
fn test_room_retention_policy_structure() {
    let policy = synapse_storage::retention::RoomRetentionPolicy {
        id: 1,
        room_id: "!room:example.com".to_string(),
        max_lifetime: Some(86_400_000),
        min_lifetime: 0,
        is_expire_on_clients: true,
        is_server_default: false,
        created_ts: 1234567890,
        updated_ts: 1234567890,
    };
    assert_eq!(policy.room_id, "!room:example.com");
    assert!(policy.max_lifetime.is_some());
    assert!(!policy.is_server_default);
}

#[test]
fn test_server_retention_policy_structure() {
    let policy = synapse_storage::retention::ServerRetentionPolicy {
        id: 1,
        max_lifetime: Some(604800000),
        min_lifetime: 0,
        is_expire_on_clients: true,
        created_ts: 1234567890,
        updated_ts: 1234567890,
    };
    assert!(policy.max_lifetime.is_some());
    assert_eq!(policy.min_lifetime, 0);
}

#[test]
fn test_retention_cleanup_log_structure() {
    let log = synapse_storage::retention::RetentionCleanupLog {
        id: 1,
        room_id: "!room:example.com".to_string(),
        events_deleted: 100,
        state_events_deleted: 5,
        media_deleted: 10,
        bytes_freed: 1024000,
        started_ts: 1234567890,
        completed_ts: Some(1234567999),
        status: "completed".to_string(),
        error_message: None,
    };
    assert_eq!(log.events_deleted, 100);
    assert_eq!(log.status, "completed");
    assert!(log.error_message.is_none());
}

#[test]
fn test_retention_cleanup_log_failed() {
    let log = synapse_storage::retention::RetentionCleanupLog {
        id: 1,
        room_id: "!room:example.com".to_string(),
        events_deleted: 0,
        state_events_deleted: 0,
        media_deleted: 0,
        bytes_freed: 0,
        started_ts: 1234567890,
        completed_ts: Some(1234567999),
        status: "failed".to_string(),
        error_message: Some("Database error".to_string()),
    };
    assert_eq!(log.status, "failed");
    assert!(log.error_message.is_some());
}

#[test]
fn test_cutoff_ts_from_days_zero_disables_cleanup() {
    assert_eq!(RetentionService::cutoff_ts_from_days(1_000, 0), None);
}

#[test]
fn test_cutoff_ts_from_days_positive_retention() {
    assert_eq!(RetentionService::cutoff_ts_from_days(172_800_000, 1), Some(86_400_000));
}

#[tokio::test]
async fn test_membership_tombstone_ttl_zero_disabled_issues_no_query() {
    // 指向不可达端口：若关闭分支真的发起了 SQL，这里会返回连接错误而不是 Ok(0)。
    let pool = Arc::new(
        sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgresql://nobody:nobody@127.0.0.1:1/never")
            .expect("lazy pool"),
    );
    let metrics = Arc::new(MetricsCollector::new());
    let service = RetentionService::new(
        Arc::new(synapse_storage::retention::RetentionStorage::new(&pool)),
        Arc::new(synapse_storage::media::ChunkedUploadStorage::new(&pool)),
        &metrics,
        Arc::new(synapse_storage::audit::AuditEventStorage::new(&pool)),
    );

    let deleted = service
        .cleanup_membership_tombstones(0, 1_700_000_000_000)
        .await
        .expect("disabled membership cleanup must not touch storage");
    assert_eq!(deleted, 0);
}
