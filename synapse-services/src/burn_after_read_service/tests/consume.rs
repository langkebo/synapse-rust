//! `schedule_burn_on_read` tests: the read-receipt entry point shared by the
//! local `/receipt` handler and federated receipt EDUs (B13).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock before epoch").as_millis() as i64
}

fn registry_row(event_id: &str, room_id: &str, sender: &str, ttl_ms: i64, state: &str) -> BurnEventRegistryRow {
    BurnEventRegistryRow {
        event_id: event_id.into(),
        room_id: room_id.into(),
        sender: sender.into(),
        ttl_ms,
        state: state.into(),
        created_at: 0,
    }
}

fn seed_registry(store: &FakeBurnStore, row: BurnEventRegistryRow) {
    let event_id = row.event_id.clone();
    store.state.lock().expect("fake mutex poisoned").burn_event_records.insert(event_id, row);
}

struct FixedEventReader(Option<serde_json::Value>);

#[async_trait::async_trait]
impl ports::BurnEventReader for FixedEventReader {
    async fn get_event(&self, _room_id: &str, _event_id: &str) -> synapse_common::ApiResult<Option<serde_json::Value>> {
        Ok(self.0.clone())
    }
}

fn make_service_with_reader(
    store: Arc<FakeBurnStore>,
    event: Option<serde_json::Value>,
) -> Arc<super::BurnAfterReadService> {
    Arc::new(
        super::BurnAfterReadService::new(store)
            .with_eligibility(Arc::new(AllowAllEligibility))
            .with_event_reader(Arc::new(FixedEventReader(event))),
    )
}

#[tokio::test]
async fn registry_row_schedules_burn_with_registered_ttl() {
    let store = Arc::new(FakeBurnStore::new());
    seed_registry(&store, registry_row("$e", "!room:ex.com", "@bob:ex.com", 30_000, "sent"));
    let svc = make_service(store.clone());

    let before = now_ms();
    let scheduled = svc.schedule_burn_on_read("@alice:ex.com", "!room:ex.com", "$e", "m.read").await;
    let after = now_ms();

    assert!(scheduled, "a federated/local read receipt must schedule the burn");
    let calls = &store.state.lock().expect("fake mutex poisoned").schedule_burn_calls;
    assert_eq!(calls.len(), 1);
    let (user, room, event, delete_ts) = &calls[0];
    assert_eq!(user, "@alice:ex.com");
    assert_eq!(room, "!room:ex.com");
    assert_eq!(event, "$e");
    assert!(
        *delete_ts >= before + 30_000 && *delete_ts <= after + 30_000,
        "delete_ts should be receipt time + registered TTL, got {delete_ts}"
    );
}

#[tokio::test]
async fn m_read_private_receipt_also_schedules() {
    let store = Arc::new(FakeBurnStore::new());
    seed_registry(&store, registry_row("$e", "!room:ex.com", "@bob:ex.com", 5_000, "sent"));
    let svc = make_service(store.clone());

    assert!(svc.schedule_burn_on_read("@alice:ex.com", "!room:ex.com", "$e", "m.read.private").await);
    assert_eq!(store.state.lock().expect("fake mutex poisoned").schedule_burn_calls.len(), 1);
}

#[tokio::test]
async fn sender_reading_own_message_does_not_schedule() {
    let store = Arc::new(FakeBurnStore::new());
    seed_registry(&store, registry_row("$e", "!room:ex.com", "@alice:ex.com", 30_000, "sent"));
    let svc = make_service(store.clone());

    assert!(!svc.schedule_burn_on_read("@alice:ex.com", "!room:ex.com", "$e", "m.read").await);
    assert!(store.state.lock().expect("fake mutex poisoned").schedule_burn_calls.is_empty());
}

#[tokio::test]
async fn cancelled_registry_row_does_not_resurrect() {
    // B15: once a room loses eligibility the task is cancelled; a later receipt
    // (e.g. a federated redelivery) must not bring it back.
    let store = Arc::new(FakeBurnStore::new());
    seed_registry(&store, registry_row("$e", "!room:ex.com", "@bob:ex.com", 30_000, "cancelled"));
    let svc = make_service(store.clone());

    assert!(!svc.schedule_burn_on_read("@alice:ex.com", "!room:ex.com", "$e", "m.read").await);
    assert!(store.state.lock().expect("fake mutex poisoned").schedule_burn_calls.is_empty());
}

#[tokio::test]
async fn redacted_registry_row_does_not_schedule() {
    let store = Arc::new(FakeBurnStore::new());
    seed_registry(&store, registry_row("$e", "!room:ex.com", "@bob:ex.com", 30_000, "redacted"));
    let svc = make_service(store.clone());

    assert!(!svc.schedule_burn_on_read("@alice:ex.com", "!room:ex.com", "$e", "m.read").await);
    assert!(store.state.lock().expect("fake mutex poisoned").schedule_burn_calls.is_empty());
}

#[tokio::test]
async fn registry_row_for_another_room_does_not_schedule() {
    let store = Arc::new(FakeBurnStore::new());
    seed_registry(&store, registry_row("$e", "!other:ex.com", "@bob:ex.com", 30_000, "sent"));
    let svc = make_service(store.clone());

    assert!(!svc.schedule_burn_on_read("@alice:ex.com", "!room:ex.com", "$e", "m.read").await);
    assert!(store.state.lock().expect("fake mutex poisoned").schedule_burn_calls.is_empty());
}

#[tokio::test]
async fn non_read_receipt_types_do_not_schedule() {
    let store = Arc::new(FakeBurnStore::new());
    seed_registry(&store, registry_row("$e", "!room:ex.com", "@bob:ex.com", 30_000, "sent"));
    let svc = make_service(store.clone());

    assert!(!svc.schedule_burn_on_read("@alice:ex.com", "!room:ex.com", "$e", "m.fully_read").await);
    assert!(store.state.lock().expect("fake mutex poisoned").schedule_burn_calls.is_empty());
}

#[tokio::test]
async fn plaintext_event_backfills_registry_then_schedules() {
    let store = Arc::new(FakeBurnStore::with_settings(BurnSettingsRow {
        user_id: "@bob:ex.com".into(),
        room_id: "!room:ex.com".into(),
        is_enabled: true,
        burn_after_ms: 30_000,
        created_ts: 0,
        updated_ts: None,
    }));
    let svc = make_service_with_reader(
        store.clone(),
        Some(serde_json::json!({
            "sender": "@bob:ex.com",
            "content": { "m.burn_after_read": { "ttl_ms": 30_000 } }
        })),
    );

    assert!(svc.schedule_burn_on_read("@alice:ex.com", "!room:ex.com", "$e", "m.read").await);

    let state = store.state.lock().expect("fake mutex poisoned");
    assert_eq!(
        state.register_burn_event_calls,
        vec![("$e".into(), "!room:ex.com".into(), "@bob:ex.com".into(), 30_000)]
    );
    assert_eq!(state.schedule_burn_calls.len(), 1);
}

#[tokio::test]
async fn plaintext_event_without_burn_settings_is_ignored() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service_with_reader(
        store.clone(),
        Some(serde_json::json!({
            "sender": "@bob:ex.com",
            "content": { "m.burn_after_read": { "ttl_ms": 30_000 } }
        })),
    );

    assert!(!svc.schedule_burn_on_read("@alice:ex.com", "!room:ex.com", "$e", "m.read").await);

    let state = store.state.lock().expect("fake mutex poisoned");
    assert!(state.register_burn_event_calls.is_empty());
    assert!(state.schedule_burn_calls.is_empty());
}
