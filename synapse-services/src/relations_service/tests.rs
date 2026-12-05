use super::*;
use crate::room::messaging::service::{MessagingService, MessagingServiceConfig};
use crate::room::summary::RoomSummaryService;
use synapse_cache::{CacheConfig, CacheManager};
use synapse_storage::relations::CreateRelationParams;
use synapse_storage::test_mocks::{
    InMemoryEventStore, InMemoryMemberStore, InMemoryRelationsStore, InMemoryRoomStore, InMemoryRoomSummaryStore,
};

/// A `RelationsService` whose write entry is a `MessagingService` backed by
/// in-memory stores, mirroring the production wiring.
fn test_service() -> RelationsService {
    let event_store = Arc::new(InMemoryEventStore::new());
    let room_summary_service = Arc::new(RoomSummaryService {
        storage: Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader: event_store.clone(),
        member_storage: Some(Arc::new(InMemoryMemberStore::new())),
    });
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let messaging = Arc::new(MessagingService::new(MessagingServiceConfig {
        event_reader: event_store.clone(),
        event_writer: event_store,
        room_storage: Arc::new(InMemoryRoomStore::new()),
        member_storage: Arc::new(InMemoryMemberStore::new()),
        server_name: "example.com".to_string(),
        beacon_service: None,
        relations_storage: Arc::new(InMemoryRelationsStore::new()),
        event_broadcaster: None,
        app_service_manager: None,
        key_rotation_manager: None,
        room_summary_service,
        cache,
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    }));
    RelationsService::new(Arc::new(InMemoryRelationsStore::new()), "example.com".to_string(), messaging)
}

fn annotation_params(room_id: &str, event_id: &str, sender: &str, key: &str) -> CreateRelationParams {
    CreateRelationParams {
        room_id: room_id.to_string(),
        event_id: event_id.to_string(),
        relates_to_event_id: "$original:example.com".to_string(),
        relation_type: "m.annotation".to_string(),
        sender: sender.to_string(),
        origin_server_ts: 1_700_000_000_000,
        content: serde_json::json!({
            "body": key,
            "m.relates_to": {
                "rel_type": "m.annotation",
                "event_id": "$original:example.com",
                "key": key
            }
        }),
    }
}

// ── send_annotation ─────────────────────────────────────────────

#[tokio::test]
async fn send_annotation_creates_and_returns_relation() {
    let svc = test_service();
    let result = svc
        .send_annotation(SendAnnotationRequest {
            room_id: "!r:example.com".to_string(),
            relates_to_event_id: "$original:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            key: "👍".to_string(),
            origin_server_ts: 1_700_000_000_000,
            txn_id: None,
        })
        .await
        .unwrap();

    assert_eq!(result.relation_type, "m.annotation");
    assert_eq!(result.sender, "@alice:example.com");
    assert!(!result.event_id.is_empty());
}

// ── send_reference ──────────────────────────────────────────────

/// Every generated relation ID must be a normal Matrix event ID: exactly
/// one leading `$` and the generating server as its origin.  The previous
/// code built them with `format!("${}", generate_event_id(room_id))`, which
/// produced `$$…:!room:server`.
#[tokio::test]
async fn relation_event_ids_are_well_formed() {
    let svc = test_service();

    let reference = svc
        .send_reference(SendReferenceRequest {
            room_id: "!r:example.com".to_string(),
            relates_to_event_id: "$original:example.com".to_string(),
            sender: "@bob:example.com".to_string(),
            content: serde_json::json!({"body": "check this out"}),
            origin_server_ts: 1_700_000_000_000,
            relation_type: None,
            txn_id: None,
        })
        .await
        .unwrap();
    assert!(reference.event_id.starts_with('$'), "got {}", reference.event_id);
    assert!(!reference.event_id.starts_with("$$"), "got {}", reference.event_id);
    assert!(reference.event_id.ends_with(":example.com"), "got {}", reference.event_id);
    assert!(!reference.event_id.contains('!'), "must not embed the room id: {}", reference.event_id);

    let replacement = svc
        .send_replacement(SendReplacementRequest {
            room_id: "!r:example.com".to_string(),
            relates_to_event_id: "$original:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            new_content: serde_json::json!({"body": "edited", "msgtype": "m.text"}),
            origin_server_ts: 1_700_000_000_000,
            txn_id: None,
        })
        .await
        .unwrap();
    assert!(replacement.event_id.starts_with('$'), "got {}", replacement.event_id);
    assert!(!replacement.event_id.starts_with("$$"), "got {}", replacement.event_id);
    assert!(replacement.event_id.ends_with(":example.com"), "got {}", replacement.event_id);
}

#[tokio::test]
async fn send_reference_adds_relates_to_content() {
    let svc = test_service();
    let result = svc
        .send_reference(SendReferenceRequest {
            room_id: "!r:example.com".to_string(),
            relates_to_event_id: "$original:example.com".to_string(),
            sender: "@bob:example.com".to_string(),
            content: serde_json::json!({"body": "check this out"}),
            origin_server_ts: 1_700_000_000_000,
            relation_type: Some("m.reference".to_string()),
            txn_id: None,
        })
        .await
        .unwrap();

    assert_eq!(result.relation_type, "m.reference");
    assert!(result.content["m.relates_to"]["event_id"].as_str() == Some("$original:example.com"));
}

#[tokio::test]
async fn send_reference_defaults_relation_type() {
    let svc = test_service();
    let result = svc
        .send_reference(SendReferenceRequest {
            room_id: "!r:example.com".to_string(),
            relates_to_event_id: "$original:example.com".to_string(),
            sender: "@bob:example.com".to_string(),
            content: serde_json::json!({"body": "note"}),
            origin_server_ts: 1_700_000_000_000,
            relation_type: None,
            txn_id: None,
        })
        .await
        .unwrap();

    assert_eq!(result.relation_type, "m.reference");
}

// ── send_replacement ────────────────────────────────────────────

#[tokio::test]
async fn send_replacement_creates_new_for_first_edit() {
    let svc = test_service();
    let result = svc
        .send_replacement(SendReplacementRequest {
            room_id: "!r:example.com".to_string(),
            relates_to_event_id: "$original:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            new_content: serde_json::json!({"body": "edited", "msgtype": "m.text"}),
            origin_server_ts: 1_700_000_000_000,
            txn_id: None,
        })
        .await
        .unwrap();

    assert_eq!(result.relation_type, "m.replace");
    assert!(result.content["m.new_content"]["body"].as_str() == Some("edited"));
}

#[tokio::test]
async fn send_replacement_persists_a_new_event_per_edit() {
    let svc = test_service();

    // First replacement
    let first = svc
        .send_replacement(SendReplacementRequest {
            room_id: "!r:example.com".to_string(),
            relates_to_event_id: "$event:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            new_content: serde_json::json!({"body": "v1"}),
            origin_server_ts: 1_700_000_000_000,
            txn_id: None,
        })
        .await
        .unwrap();

    // Second replacement — each edit is its own persisted event, so the id
    // differs and the previous index row is not overwritten.
    let second = svc
        .send_replacement(SendReplacementRequest {
            room_id: "!r:example.com".to_string(),
            relates_to_event_id: "$event:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            new_content: serde_json::json!({"body": "v2"}),
            origin_server_ts: 1_700_000_000_001,
            txn_id: None,
        })
        .await
        .unwrap();

    assert_ne!(second.event_id, first.event_id, "each edit must be a distinct persisted event");
    let latest = svc
        .storage
        .get_replacement("!r:example.com", "$event:example.com", "@alice:example.com")
        .await
        .unwrap()
        .expect("the latest replacement must be indexed");
    assert_eq!(latest.event_id, second.event_id);
}

/// U-20: relation senders must persist a real event through the shared write
/// entry and index it under the id the write produced.
#[tokio::test]
async fn send_annotation_persists_event_and_indexes_its_final_id() {
    let svc = test_service();
    let result = svc
        .send_annotation(SendAnnotationRequest {
            room_id: "!r:example.com".to_string(),
            relates_to_event_id: "$original:example.com".to_string(),
            sender: "@alice:example.com".to_string(),
            key: "👍".to_string(),
            origin_server_ts: 1_700_000_000_000,
            txn_id: None,
        })
        .await
        .unwrap();

    // The index row carries the persisted id...
    assert_eq!(
        result.event_id,
        svc.storage.get_relation("!r:example.com", &result.event_id).await.unwrap().unwrap().event_id
    );
    // ...and the event itself exists with the right type and relation fields.
    let event = svc.messaging.get_event_record(&result.event_id).await.unwrap().expect("event must be persisted");
    assert_eq!(event.event_type, "m.reaction");
    assert_eq!(event.content["m.relates_to"]["rel_type"], "m.annotation");
    assert_eq!(event.content["m.relates_to"]["event_id"], "$original:example.com");
    assert_eq!(event.content["m.relates_to"]["key"], "👍");
}

// ── redact_relation (ACL) ───────────────────────────────────────

#[tokio::test]
async fn redact_own_relation_succeeds() {
    let svc = test_service();
    // Pre-seed a relation by the same sender
    svc.storage
        .create_relation(annotation_params("!r:example.com", "$ev:example.com", "@alice:example.com", "👍"))
        .await
        .unwrap();

    let result = svc.redact_relation("!r:example.com", "$ev:example.com", "@alice:example.com").await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn redact_another_users_relation_is_forbidden() {
    let svc = test_service();
    // Pre-seed a relation by Alice
    svc.storage
        .create_relation(annotation_params("!r:example.com", "$ev:example.com", "@alice:example.com", "👍"))
        .await
        .unwrap();

    // Bob tries to redact Alice's relation
    let result = svc.redact_relation("!r:example.com", "$ev:example.com", "@bob:example.com").await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("Cannot redact another user"));
}

#[tokio::test]
async fn redact_nonexistent_relation_still_calls_redact() {
    // Even if relation doesn't exist, redact proceeds (no ACL violation)
    let svc = test_service();
    let result = svc.redact_relation("!r:example.com", "$nonexistent:example.com", "@alice:example.com").await;
    assert!(result.is_ok());
}

// ── annotation_exists ───────────────────────────────────────────

#[tokio::test]
async fn annotation_exists_returns_true_when_present() {
    let svc = test_service();
    svc.storage
        .create_relation(annotation_params("!r:example.com", "$ev:example.com", "@alice:example.com", "👍"))
        .await
        .unwrap();

    let exists =
        svc.annotation_exists("!r:example.com", "$original:example.com", "@alice:example.com", "👍").await.unwrap();
    assert!(exists);
}

#[tokio::test]
async fn annotation_exists_returns_false_when_not_present() {
    let svc = test_service();
    let exists =
        svc.annotation_exists("!r:example.com", "$original:example.com", "@alice:example.com", "👍").await.unwrap();
    assert!(!exists);
}

/// BUS-24: the key is part of an annotation's identity — a `👎` must not make a
/// `👍` probe report "present".
#[tokio::test]
async fn annotation_exists_is_key_aware() {
    let svc = test_service();
    svc.storage
        .create_relation(annotation_params("!r:example.com", "$ev:example.com", "@alice:example.com", "👎"))
        .await
        .unwrap();

    let thumbs_up =
        svc.annotation_exists("!r:example.com", "$original:example.com", "@alice:example.com", "👍").await.unwrap();
    let thumbs_down =
        svc.annotation_exists("!r:example.com", "$original:example.com", "@alice:example.com", "👎").await.unwrap();

    assert!(!thumbs_up, "a different reaction key must not satisfy the probe");
    assert!(thumbs_down);
}

// ── get_relations pagination over hidden history (BUS-20) ───────

/// Same wiring as [`test_service`] but exposes the shared event store so a test
/// can seed the `m.room.history_visibility` / `m.room.member` events that drive
/// the history cut used by `get_relations`.
fn service_with_shared_event_store() -> (RelationsService, Arc<InMemoryEventStore>) {
    let event_store = Arc::new(InMemoryEventStore::new());
    let room_summary_service = Arc::new(RoomSummaryService {
        storage: Arc::new(InMemoryRoomSummaryStore::new()),
        event_reader: event_store.clone(),
        member_storage: Some(Arc::new(InMemoryMemberStore::new())),
    });
    let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
    let messaging = Arc::new(MessagingService::new(MessagingServiceConfig {
        event_reader: event_store.clone(),
        event_writer: event_store.clone(),
        room_storage: Arc::new(InMemoryRoomStore::new()),
        member_storage: Arc::new(InMemoryMemberStore::new()),
        server_name: "example.com".to_string(),
        beacon_service: None,
        relations_storage: Arc::new(InMemoryRelationsStore::new()),
        event_broadcaster: None,
        app_service_manager: None,
        key_rotation_manager: None,
        room_summary_service,
        cache,
        resolution_cache: crate::room::state_record::ResolutionCache::default(),
        event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
    }));
    (RelationsService::new(Arc::new(InMemoryRelationsStore::new()), "example.com".to_string(), messaging), event_store)
}

fn make_event(
    event_id: &str,
    room_id: &str,
    event_type: &str,
    state_key: Option<&str>,
    content: serde_json::Value,
    stream_ordering: i64,
) -> synapse_storage::event::RoomEvent {
    synapse_storage::event::RoomEvent {
        event_id: event_id.to_string(),
        room_id: room_id.to_string(),
        user_id: "@alice:example.com".to_string(),
        event_type: event_type.to_string(),
        content,
        state_key: state_key.map(str::to_string),
        depth: 0,
        origin_server_ts: stream_ordering,
        processed_ts: stream_ordering,
        not_before: 0,
        status: None,
        origin: "self".to_string(),
        stream_ordering: Some(stream_ordering),
        redacts: None,
        unsigned: None,
    }
}

fn relation_at(room_id: &str, event_id: &str, ts: i64) -> CreateRelationParams {
    CreateRelationParams {
        room_id: room_id.to_string(),
        event_id: event_id.to_string(),
        relates_to_event_id: "$original:example.com".to_string(),
        relation_type: "m.reference".to_string(),
        sender: "@u:example.com".to_string(),
        origin_server_ts: ts,
        content: serde_json::json!({}),
    }
}

/// BUS-20: when the first raw page is entirely hidden by
/// `m.room.history_visibility`, the service must keep walking until it fills the
/// page instead of returning an empty `chunk` with no `next_batch`.
#[tokio::test]
async fn bus20_hidden_prefix_does_not_truncate_pagination() {
    let (svc, event_store) = service_with_shared_event_store();
    let room = "!r:example.com";
    event_store
        .seed_events(vec![
            make_event(
                "$vis",
                room,
                "m.room.history_visibility",
                Some(""),
                serde_json::json!({"history_visibility": "joined"}),
                1,
            ),
            make_event(
                "$join",
                room,
                "m.room.member",
                Some("@alice:example.com"),
                serde_json::json!({"membership": "join"}),
                1000,
            ),
        ])
        .await;

    // Two relations before the join boundary (hidden) followed by three after it
    // (visible). The mock paginates by `origin_server_ts` in ascending order.
    for (id, ts) in [("$h1", 100i64), ("$h2", 200), ("$h3", 300), ("$v1", 1000), ("$v2", 1100), ("$v3", 1200)] {
        svc.storage.create_relation(relation_at(room, id, ts)).await.unwrap();
    }

    let resp = svc
        .get_relations(
            room,
            "@alice:example.com",
            "$original:example.com",
            RelationQuery { limit: Some(2), ..Default::default() },
        )
        .await
        .unwrap();

    // First raw page ([h1, h2]) is fully hidden; the fix must skip it and return
    // the first visible relations rather than an empty chunk.
    let timestamps: Vec<i64> = resp.chunk.iter().map(|v| v["origin_server_ts"].as_i64().unwrap()).collect();
    assert_eq!(timestamps, vec![1000, 1100], "hidden prefix must be skipped, not surfaced");
    assert_eq!(resp.chunk.len(), 2, "the page must be filled with visible relations");
    assert!(resp.next_batch.is_some(), "more visible relations remain, so pagination must continue");
}

// ── get_aggregations ────────────────────────────────────────────

#[tokio::test]
async fn get_aggregations_returns_empty_for_no_annotations() {
    let svc = test_service();
    let agg = svc.get_aggregations("!r:example.com", "@alice:example.com", "$event:example.com").await.unwrap();
    assert!(agg.chunk.is_empty());
}

#[tokio::test]
async fn get_aggregations_groups_annotations() {
    let svc = test_service();
    svc.storage
        .create_relation(annotation_params("!r:example.com", "$a1:example.com", "@u1:example.com", "👍"))
        .await
        .unwrap();
    svc.storage
        .create_relation(annotation_params("!r:example.com", "$a2:example.com", "@u2:example.com", "👍"))
        .await
        .unwrap();
    svc.storage
        .create_relation(annotation_params("!r:example.com", "$a3:example.com", "@u3:example.com", "👎"))
        .await
        .unwrap();

    let agg = svc.get_aggregations("!r:example.com", "@alice:example.com", "$original:example.com").await.unwrap();
    assert_eq!(agg.chunk.len(), 2); // 👍 and 👎
    assert!(agg.chunk.iter().any(|a| a.key.as_deref() == Some("👍") && a.count == 2));
    assert!(agg.chunk.iter().any(|a| a.key.as_deref() == Some("👎") && a.count == 1));
}
