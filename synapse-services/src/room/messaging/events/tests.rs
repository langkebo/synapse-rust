use serde_json::json;
use synapse_storage::CreateEventParams;

use super::*;
use crate::room::messaging::service::{MessagingService, MessagingServiceConfig};
use crate::room::summary::RoomSummaryService;
use std::sync::Arc;
use synapse_cache::{CacheConfig, CacheManager};
use synapse_storage::event::RoomEvent;
use synapse_storage::test_mocks::{
    InMemoryEventStore, InMemoryMemberStore, InMemoryRelationsStore, InMemoryRoomStore, InMemoryRoomSummaryStore,
};

/// Build a minimal MessagingService backed by in-memory stores, with the
/// given event admission gate injected at the seam.
// reason: 测试装配辅助按 async 约定保留，调用点统一 .await；函数体无异步操作
#[allow(clippy::unused_async)]
async fn make_service_with_gate(gate: Arc<dyn crate::module_service::EventAdmissionGate>) -> MessagingService {
    let event_store = Arc::new(InMemoryEventStore::new());
    let room_summary_service = Arc::new(RoomSummaryService {
        storage: Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader: event_store.clone(),
        member_storage: Some(Arc::new(InMemoryMemberStore::new())),
    });
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    MessagingService::new(MessagingServiceConfig {
        event_reader: event_store.clone(),
        event_writer: event_store,
        room_storage: Arc::new(InMemoryRoomStore::new()),
        member_storage: Arc::new(InMemoryMemberStore::new()),
        server_name: "test.example.com".to_string(),
        beacon_service: None,
        relations_storage: Arc::new(InMemoryRelationsStore::new()),
        event_broadcaster: None,
        app_service_manager: None,
        key_rotation_manager: None,
        room_summary_service,
        cache,
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        event_admission_gate: gate,
    })
}

/// Build a minimal MessagingService backed by in-memory stores.
async fn make_service() -> MessagingService {
    make_service_with_gate(Arc::new(crate::test_mocks::FakeEventAdmissionGate::new())).await
}

/// Seeded service variant — populates the in-memory event store before construction.
async fn make_service_with_events(events: Vec<RoomEvent>) -> MessagingService {
    let event_store = Arc::new(InMemoryEventStore::new());
    event_store.seed_events(events).await;
    let room_summary_service = Arc::new(RoomSummaryService {
        storage: Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader: event_store.clone(),
        member_storage: Some(Arc::new(InMemoryMemberStore::new())),
    });
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    MessagingService::new(MessagingServiceConfig {
        event_reader: event_store.clone(),
        event_writer: event_store,
        room_storage: Arc::new(InMemoryRoomStore::new()),
        member_storage: Arc::new(InMemoryMemberStore::new()),
        server_name: "test.example.com".to_string(),
        beacon_service: None,
        relations_storage: Arc::new(InMemoryRelationsStore::new()),
        event_broadcaster: None,
        app_service_manager: None,
        key_rotation_manager: None,
        room_summary_service,
        cache,
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    })
}

fn make_event(event_id: &str, room_id: &str, user_id: &str, event_type: &str, content: serde_json::Value) -> RoomEvent {
    RoomEvent {
        event_id: event_id.to_string(),
        room_id: room_id.to_string(),
        user_id: user_id.to_string(),
        event_type: event_type.to_string(),
        content,
        state_key: None,
        depth: 0,
        origin_server_ts: 0,
        processed_ts: 0,
        not_before: 0,
        status: None,
        origin: String::new(),
        stream_ordering: None,
        redacts: None,
        unsigned: None,
    }
}

// -------------------------------------------------------------------------
// get_event_record / get_event_record_in_room
// -------------------------------------------------------------------------

#[tokio::test]
async fn get_event_record_returns_none_when_event_not_found() {
    let svc = make_service().await;
    let result = svc.get_event_record("$nonexistent:ex.com").await.unwrap();
    assert!(result.is_none());
}

#[tokio::test]
async fn get_event_record_returns_some_when_event_exists() {
    let event = make_event("$e1:ex.com", "!room:ex.com", "@alice:ex.com", "m.room.message", json!({"body": "hello"}));
    let svc = make_service_with_events(vec![event]).await;
    let result = svc.get_event_record("$e1:ex.com").await.unwrap();
    assert!(result.is_some());
    assert_eq!(result.unwrap().event_id, "$e1:ex.com");
}

#[tokio::test]
async fn get_event_record_in_room_returns_error_when_event_not_found() {
    let svc = make_service().await;
    let result = svc.get_event_record_in_room("!room:ex.com", "$nonexistent:ex.com").await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("not found"), "expected not_found error, got: {err}");
}

#[tokio::test]
async fn get_event_record_in_room_returns_error_when_event_in_different_room() {
    let event = make_event("$e2:ex.com", "!other:ex.com", "@alice:ex.com", "m.room.message", json!({"body": "hi"}));
    let svc = make_service_with_events(vec![event]).await;
    let result = svc.get_event_record_in_room("!room:ex.com", "$e2:ex.com").await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().to_lowercase().contains("room"), "expected room mismatch error, got: {err}");
}

#[tokio::test]
async fn get_event_record_in_room_returns_event_when_room_matches() {
    let event = make_event("$e3:ex.com", "!room:ex.com", "@alice:ex.com", "m.room.message", json!({"body": "hello"}));
    let svc = make_service_with_events(vec![event]).await;
    let result = svc.get_event_record_in_room("!room:ex.com", "$e3:ex.com").await;
    assert!(result.is_ok());
    assert_eq!(result.unwrap().event_id, "$e3:ex.com");
}

// -------------------------------------------------------------------------
// find_event_by_timestamp
// -------------------------------------------------------------------------

#[tokio::test]
async fn find_event_by_timestamp_returns_none_when_no_event_exists() {
    let svc = make_service().await;
    let result = svc.find_event_by_timestamp("!room:ex.com", 1000, true).await.unwrap();
    assert!(result.is_none());
}

// -------------------------------------------------------------------------
// get_state_events / get_state_events_by_type / get_state_event_records
// -------------------------------------------------------------------------

#[tokio::test]
async fn get_state_events_returns_empty_when_room_has_no_state() {
    let svc = make_service().await;
    let result = svc.get_state_events("!room:ex.com").await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn get_state_events_by_type_returns_empty_for_unknown_type() {
    let svc = make_service().await;
    let result = svc.get_state_events_by_type("!room:ex.com", "m.room.does_not_exist").await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn get_state_events_at_or_before_returns_empty_when_no_events_before() {
    let svc = make_service().await;
    let result = svc.get_state_events_at_or_before("!room:ex.com", 0).await.unwrap();
    assert!(result.is_empty());
}

// -------------------------------------------------------------------------
// get_event / get_room_events variants
// -------------------------------------------------------------------------

#[tokio::test]
async fn get_event_returns_error_when_not_found() {
    let svc = make_service().await;
    let result = svc.get_event("!room:ex.com", "$nonexistent:ex.com").await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("not found"), "expected not_found error, got: {err}");
}

#[tokio::test]
async fn get_event_returns_error_when_event_in_different_room() {
    let event = make_event("$e4:ex.com", "!other:ex.com", "@alice:ex.com", "m.room.message", json!({"body": "hi"}));
    let svc = make_service_with_events(vec![event]).await;
    let result = svc.get_event("!room:ex.com", "$e4:ex.com").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn get_room_events_returns_empty_when_no_events() {
    let svc = make_service().await;
    let result = svc.get_room_events("!room:ex.com", 20).await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn get_room_events_by_type_returns_empty_when_no_matches() {
    let svc = make_service().await;
    let result = svc.get_room_events_by_type("!room:ex.com", "m.room.unknown", 10, 0).await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn get_pending_events_returns_empty_when_no_pending() {
    let svc = make_service().await;
    let result = svc.get_pending_events("!room:ex.com", 10).await.unwrap();
    assert!(result.is_empty());
}

// -------------------------------------------------------------------------
// get_room_events_paginated_admin / get_event_context_admin
// -------------------------------------------------------------------------

#[tokio::test]
async fn get_room_events_paginated_admin_returns_empty_when_no_events() {
    let svc = make_service().await;
    let result = svc.get_room_events_paginated_admin("!room:ex.com", None, 10, "b").await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn get_event_context_admin_returns_error_when_event_not_found() {
    let svc = make_service().await;
    let result = svc.get_event_context_admin("!room:ex.com", "$nonexistent:ex.com", 5).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    // Assert the machine-readable kind, not the human message: the storage
    // layer maps `EventNotFound(event_id)` to `ApiError::not_found(event_id)`,
    // so `Display` is `M_NOT_FOUND: $nonexistent:ex.com` and an
    // `err.to_string().contains("not found")` assertion can never hold. The
    // kind is the contract; the message may legitimately be the event id.
    assert!(err.is_not_found(), "a missing event must surface as NotFound (errcode M_NOT_FOUND), got: {err}");
}

#[tokio::test]
async fn get_event_context_admin_returns_error_when_event_in_different_room() {
    let event = make_event("$e5:ex.com", "!other:ex.com", "@alice:ex.com", "m.room.message", json!({"body": "hi"}));
    let svc = make_service_with_events(vec![event]).await;
    let result = svc.get_event_context_admin("!room:ex.com", "$e5:ex.com", 5).await;
    assert!(result.is_err());
}

// -------------------------------------------------------------------------
// search_room_messages_admin
// -------------------------------------------------------------------------

#[tokio::test]
async fn search_room_messages_admin_returns_empty_when_no_matches() {
    let svc = make_service().await;
    let result = svc.search_room_messages_admin("!room:ex.com", "nonexistent_pattern", 10, None, None).await.unwrap();
    assert!(result.is_empty());
}

// -------------------------------------------------------------------------
// get_forward_extremities_count / count_events_by_status
// -------------------------------------------------------------------------

#[tokio::test]
async fn get_forward_extremities_count_returns_zero_when_no_events() {
    let svc = make_service().await;
    let result = svc.get_forward_extremities_count("!room:ex.com").await.unwrap();
    assert_eq!(result, 0);
}

#[tokio::test]
async fn count_events_by_status_returns_zero_when_no_events() {
    let svc = make_service().await;
    let result = svc.count_events_by_status("!room:ex.com", "some_status").await;
    assert_eq!(result, 0);
}

// -------------------------------------------------------------------------
// redact_event_content
// -------------------------------------------------------------------------

#[tokio::test]
async fn redact_event_content_succeeds_when_event_exists() {
    let event = make_event("$e6:ex.com", "!room:ex.com", "@alice:ex.com", "m.room.message", json!({"body": "hello"}));
    let svc = make_service_with_events(vec![event]).await;
    // Should not panic — redact succeeds even with no-op mock.
    svc.redact_event_content("$e6:ex.com", "!room:ex.com", Some("$redaction:ex.com")).await.unwrap();
}

// -------------------------------------------------------------------------
// get_event_signatures / find_missing_event_ids / get_missing_events_between
// -------------------------------------------------------------------------

#[tokio::test]
async fn get_event_signatures_returns_empty_when_no_signatures() {
    let svc = make_service().await;
    let result = svc.get_event_signatures("$e1:ex.com").await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn find_missing_event_ids_returns_empty_when_all_exist() {
    let event = make_event("$e7:ex.com", "!room:ex.com", "@alice:ex.com", "m.room.message", json!({"body": "hi"}));
    let svc = make_service_with_events(vec![event]).await;
    let result = svc.find_missing_event_ids(&["$e7:ex.com".to_string()]).await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn find_missing_event_ids_returns_missing_ids() {
    let svc = make_service().await;
    let result = svc.find_missing_event_ids(&["$missing:ex.com".to_string()]).await.unwrap();
    assert_eq!(result, vec!["$missing:ex.com"]);
}

#[tokio::test]
async fn get_missing_events_between_returns_empty_when_no_missing() {
    let svc = make_service().await;
    let result = svc.get_missing_events_between("!room:ex.com", &[], &[], 10).await.unwrap();
    // InMemoryEventStore returns empty vec for this path.
    assert!(result.is_empty());
}

// -------------------------------------------------------------------------
// get_daily_message_count
// -------------------------------------------------------------------------

#[tokio::test]
async fn get_daily_message_count_returns_zero_when_no_messages() {
    let svc = make_service().await;
    let result = svc.get_daily_message_count().await.unwrap();
    assert_eq!(result, 0);
}

// -------------------------------------------------------------------------
// get_pinned_event_ids / set_pinned_event_ids
// -------------------------------------------------------------------------

#[tokio::test]
async fn get_pinned_event_ids_returns_empty_when_no_pinned_events() {
    let svc = make_service().await;
    let result = svc.get_pinned_event_ids("!room:ex.com").await.unwrap();
    assert!(result.is_empty());
}

#[tokio::test]
async fn set_pinned_event_ids_succeeds_with_empty_list() {
    let svc = make_service().await;
    // Should not panic — InMemoryEventStore::create_event is a no-op.
    svc.set_pinned_event_ids("!room:ex.com", "@alice:ex.com", &[]).await.unwrap();
}

#[tokio::test]
async fn set_pinned_event_ids_succeeds_with_non_empty_list() {
    let svc = make_service().await;
    svc.set_pinned_event_ids("!room:ex.com", "@alice:ex.com", &["$pinned:ex.com".to_string()]).await.unwrap();
}

// -------------------------------------------------------------------------
// report_event (thin wrapper around event_writer::report_event)
// -------------------------------------------------------------------------

#[tokio::test]
async fn report_event_succeeds_for_nonexistent_event() {
    let svc = make_service().await;
    // InMemoryEventStore::report_event is a no-op returning Ok(1).
    let result = svc.report_event("$missing:ex.com", "!room:ex.com", "@alice:ex.com", Some("spam"), -100).await;
    assert!(result.is_ok(), "report_event should not fail for missing event: {:?}", result);
}

// -------------------------------------------------------------------------
// Redaction placement by room version (B1)
// -------------------------------------------------------------------------

/// Like `make_service`, but seeds a room with `version` into the in-memory
/// room store so the room-version branch in `create_event` can be asserted.
async fn make_service_with_room(room_id: &str, version: &str) -> MessagingService {
    let event_store = Arc::new(InMemoryEventStore::new());
    let room_store = Arc::new(InMemoryRoomStore::new());
    room_store.create_room(room_id, "@alice:test.example.com", "invite", version, false).await.expect("seed room");
    let room_summary_service = Arc::new(RoomSummaryService {
        storage: Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader: event_store.clone(),
        member_storage: Some(Arc::new(InMemoryMemberStore::new())),
    });
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    MessagingService::new(MessagingServiceConfig {
        event_reader: event_store.clone(),
        event_writer: event_store,
        room_storage: room_store,
        member_storage: Arc::new(InMemoryMemberStore::new()),
        server_name: "test.example.com".to_string(),
        beacon_service: None,
        relations_storage: Arc::new(InMemoryRelationsStore::new()),
        event_broadcaster: None,
        app_service_manager: None,
        key_rotation_manager: None,
        room_summary_service,
        cache,
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    })
}

fn redaction_params(room_id: &str, target: &str) -> CreateEventParams {
    CreateEventParams {
        event_id: "$redaction:test.example.com".to_string(),
        room_id: room_id.to_string(),
        user_id: "@alice:test.example.com".to_string(),
        event_type: "m.room.redaction".to_string(),
        content: serde_json::json!({ "reason": "spam" }),
        state_key: None,
        origin_server_ts: 1_700_000_000_000,
        redacts: Some(target.to_string()),
    }
}

#[tokio::test]
async fn create_redaction_in_v11_room_puts_target_in_content() {
    let svc = make_service_with_room("!v11:test.example.com", "11").await;
    let event = svc
        .create_event(redaction_params("!v11:test.example.com", "$target:test.example.com"), None)
        .await
        .expect("create redaction");
    assert_eq!(
        event.content.get("redacts").and_then(|v| v.as_str()),
        Some("$target:test.example.com"),
        "v11+ 必须在 content.redacts 携带目标，实际 content = {}",
        event.content
    );
    assert_eq!(event.redacts.as_deref(), Some("$target:test.example.com"), "DB 列仍应填充");
}

#[tokio::test]
async fn create_redaction_in_v10_room_keeps_content_clean() {
    let svc = make_service_with_room("!v10:test.example.com", "10").await;
    let event = svc
        .create_event(redaction_params("!v10:test.example.com", "$target:test.example.com"), None)
        .await
        .expect("create redaction");
    assert!(
        event.content.get("redacts").is_none(),
        "v1-v10 不得写入 content.redacts，实际 content = {}",
        event.content
    );
    assert_eq!(event.redacts.as_deref(), Some("$target:test.example.com"));
}

// -------------------------------------------------------------------------
// Event admission gate (third-party `check_event_allowed`, D-1)
// -------------------------------------------------------------------------

fn message_params(room_id: &str) -> CreateEventParams {
    CreateEventParams {
        event_id: "$msg:test.example.com".to_string(),
        room_id: room_id.to_string(),
        user_id: "@alice:test.example.com".to_string(),
        event_type: "m.room.message".to_string(),
        content: serde_json::json!({ "body": "hello", "msgtype": "m.text" }),
        state_key: None,
        origin_server_ts: 1_700_000_000_000,
        redacts: None,
    }
}

#[tokio::test]
async fn create_event_denied_by_admission_rule_returns_forbidden() {
    let svc = make_service_with_gate(Arc::new(crate::test_mocks::FakeEventAdmissionGate::denying("no spam"))).await;
    let err = svc
        .create_event(message_params("!room:test.example.com"), None)
        .await
        .expect_err("a refusing rule must fail the local write");
    assert!(err.is_forbidden(), "expected 403, got: {err:?}");
    assert!(err.message().contains("no spam"), "the rule's reason must surface, got: {}", err.message());
}

#[tokio::test]
async fn create_event_applies_rule_rewritten_content() {
    let rewritten = serde_json::json!({ "body": "rewritten", "msgtype": "m.text" });
    let svc =
        make_service_with_gate(Arc::new(crate::test_mocks::FakeEventAdmissionGate::rewriting(rewritten.clone()))).await;
    let event = svc.create_event(message_params("!room:test.example.com"), None).await.expect("admitted event");
    assert_eq!(event.content, rewritten, "the local write path must persist the rule's content");
}

#[tokio::test]
async fn create_event_with_graph_denied_by_admission_rule_returns_forbidden() {
    let svc = make_service_with_gate(Arc::new(crate::test_mocks::FakeEventAdmissionGate::denying("not allowed"))).await;
    let err = svc
        .create_event_with_graph(message_params("!room:test.example.com"), &[], &[], 1, None)
        .await
        .expect_err("a refusing rule must fail the inbound write");
    assert!(err.is_forbidden(), "expected 403, got: {err:?}");
}

#[tokio::test]
async fn create_event_with_graph_ignores_rule_modified_content() {
    let rewritten = serde_json::json!({ "body": "rewritten", "msgtype": "m.text" });
    let svc = make_service_with_gate(Arc::new(crate::test_mocks::FakeEventAdmissionGate::rewriting(rewritten))).await;
    let event = svc
        .create_event_with_graph(message_params("!room:test.example.com"), &[], &[], 1, None)
        .await
        .expect("admitted event");
    assert_eq!(
        event.content,
        serde_json::json!({ "body": "hello", "msgtype": "m.text" }),
        "an inbound PDU is already signed and hashed by its origin — a rule may refuse it but not rewrite it"
    );
}

#[tokio::test]
async fn create_event_short_circuits_when_no_rules_are_registered() {
    // `unregistered_denial` would refuse if consulted; the `has_event_rules`
    // fast path must skip it. Delete that check and this test goes red.
    let svc = make_service_with_gate(Arc::new(crate::test_mocks::FakeEventAdmissionGate::unregistered_denial(
        "must not be consulted",
    )))
    .await;
    svc.create_event(message_params("!room:test.example.com"), None)
        .await
        .expect("the rule-less fast path must not consult the gate");
}

/// BE-12: only the btree tuple-size rejection becomes `413 M_TOO_LARGE`;
/// every other `54000` (or any other SQLSTATE) stays an internal error.
#[test]
fn storage_limit_exceeded_matches_only_the_btree_tuple_limit() {
    assert!(is_storage_limit_exceeded(
        Some("54000"),
        "index row size 2728 exceeds btree version 4 maximum 2704 for index \"idx_events_sync_covering\""
    ));
    assert!(!is_storage_limit_exceeded(Some("54000"), "row is too large"));
    assert!(!is_storage_limit_exceeded(Some("23505"), "index row size 2728 exceeds btree version 4 maximum 2704"));
    assert!(!is_storage_limit_exceeded(None, "index row size 2728 exceeds btree version 4 maximum 2704"));
}
