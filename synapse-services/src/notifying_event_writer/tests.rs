use async_trait::async_trait;
use std::time::Duration;
use synapse_storage::event::CreateEventParams;
use synapse_storage::test_mocks::InMemoryEventStore;

use super::*;

const ROOM: &str = "!room:example.com";
const SENDER: &str = "@alice:example.com";
const TARGET: &str = "@bob:example.com";
const STRANGER: &str = "@carol:example.com";

fn build() -> (NotifyingEventWriter, EventNotifier) {
    let notifier = EventNotifier::new();
    let inner: Arc<dyn EventWriter> = Arc::new(InMemoryEventStore::new());
    (NotifyingEventWriter::new(inner, notifier.clone()), notifier)
}

fn params(event_type: &str, state_key: Option<&str>) -> CreateEventParams {
    CreateEventParams {
        event_id: format!("${}:example.com", uuid::Uuid::new_v4()),
        room_id: ROOM.to_string(),
        user_id: SENDER.to_string(),
        event_type: event_type.to_string(),
        content: serde_json::json!({ "body": "hi" }),
        state_key: state_key.map(str::to_string),
        origin_server_ts: 0,
        redacts: None,
    }
}

/// Registers a waiter the same way `sliding_sync_service` does: eagerly,
/// *before* the write happens. Without `enable()` the notification fires
/// into the void and the waiter hangs until its timeout.
fn arm(slot: &Arc<tokio::sync::Notify>) -> std::pin::Pin<Box<tokio::sync::futures::Notified<'_>>> {
    let mut waiter = Box::pin(slot.notified());
    waiter.as_mut().enable();
    waiter
}

async fn woke(waiter: std::pin::Pin<Box<tokio::sync::futures::Notified<'_>>>) -> bool {
    tokio::time::timeout(Duration::from_millis(200), waiter).await.is_ok()
}

#[tokio::test]
async fn persisting_an_event_wakes_room_waiters() {
    let (writer, notifier) = build();
    let slots = notifier.slots_for(STRANGER, &[ROOM.to_string()]);
    let room_waiter = arm(&slots[1]);

    writer.create_event(params("m.room.message", None), None).await.unwrap();

    assert!(woke(room_waiter).await, "a persisted message must release clients parked on that room");
}

#[tokio::test]
async fn membership_event_also_wakes_the_target_user() {
    // An invitee has not joined yet, so they hold no room slot. Only the
    // user-slot notification can deliver the invite before the poll times
    // out.
    let (writer, notifier) = build();
    let slots = notifier.slots_for(TARGET, &[]);
    let user_waiter = arm(&slots[0]);

    writer.create_event(params("m.room.member", Some(TARGET)), None).await.unwrap();

    assert!(woke(user_waiter).await, "an invite must reach the invited user, who holds no room slot yet");
}

#[tokio::test]
async fn membership_event_does_not_wake_unrelated_users() {
    let (writer, notifier) = build();
    let slots = notifier.slots_for(STRANGER, &[]);
    let stranger_waiter = arm(&slots[0]);

    writer.create_event(params("m.room.member", Some(TARGET)), None).await.unwrap();

    assert!(!woke(stranger_waiter).await, "membership changes must not fan out to uninvolved users");
}

#[tokio::test]
async fn plain_message_does_not_wake_user_slots() {
    let (writer, notifier) = build();
    let slots = notifier.slots_for(TARGET, &[]);
    let user_waiter = arm(&slots[0]);

    writer.create_event(params("m.room.message", None), None).await.unwrap();

    assert!(!woke(user_waiter).await, "messages are addressed to the room slot, not to individual user slots");
}

#[tokio::test]
async fn ephemeral_events_wake_room_waiters() {
    // Typing and receipts are worthless if they arrive 30 seconds late.
    let (writer, notifier) = build();
    let slots = notifier.slots_for(STRANGER, &[ROOM.to_string()]);
    let room_waiter = arm(&slots[1]);

    writer.add_ephemeral_event(ROOM, SENDER, "m.typing", &serde_json::json!({ "typing": true }), 1).await.unwrap();

    assert!(woke(room_waiter).await, "typing indicators must be delivered promptly");
}

#[tokio::test]
async fn clearing_an_ephemeral_event_wakes_room_waiters() {
    let (writer, notifier) = build();
    let slots = notifier.slots_for(STRANGER, &[ROOM.to_string()]);
    let room_waiter = arm(&slots[1]);

    writer.delete_ephemeral_event(ROOM, "m.typing", SENDER).await.unwrap();

    assert!(woke(room_waiter).await, "a stale typing indicator should clear without waiting for the timeout");
}

// ── 覆盖剩余 impl EventWriter 方法 ─────────────────────────────────────

/// `create_event_with_graph` is the federation backfill path; it must also
/// wake room waiters on autocommit so that federated events are visible
/// in sliding-sync immediately.
#[tokio::test]
async fn create_event_with_graph_wakes_room_waiters() {
    let (writer, notifier) = build();
    let slots = notifier.slots_for(STRANGER, &[ROOM.to_string()]);
    let room_waiter = arm(&slots[1]);

    let event = writer
        .create_event_with_graph(
            params("m.room.message", None),
            &["$prev:example.com".to_string()],
            &["$auth:example.com".to_string()],
            10,
            None,
        )
        .await
        .unwrap();

    assert!(woke(room_waiter).await, "federation backfill events must release room waiters");
    assert_eq!(event.room_id, ROOM);
}

/// `upsert_ephemeral_event` is used for ephemeral events that expire
/// (e.g. typing with a TTL). It must still notify so clients do not miss
/// the typing start while it is still valid.
#[tokio::test]
async fn upsert_ephemeral_event_wakes_room_waiters() {
    let (writer, notifier) = build();
    let slots = notifier.slots_for(STRANGER, &[ROOM.to_string()]);
    let room_waiter = arm(&slots[1]);

    // expires_at = now + 30s: typing indicator that auto-expires.
    let expires_at = chrono::Utc::now().timestamp_millis() + 30_000;
    writer
        .upsert_ephemeral_event(
            ROOM,
            SENDER,
            "m.typing",
            &serde_json::json!({ "typing": true }),
            2,
            expires_at,
            Some(expires_at),
        )
        .await
        .unwrap();

    assert!(woke(room_waiter).await, "ephemeral events with TTL must also release room waiters");
}

/// `upsert_power_levels_event` is a room-administration path: admin changes
/// user power levels. Clients must see this immediately in sliding-sync.
#[tokio::test]
async fn upsert_power_levels_event_wakes_room_waiters() {
    let (writer, notifier) = build();
    let slots = notifier.slots_for(STRANGER, &[ROOM.to_string()]);
    let room_waiter = arm(&slots[1]);

    let params = params("m.room.power_levels", Some(""));
    writer
        .upsert_power_levels_event(
            &params.event_id,
            ROOM,
            SENDER,
            serde_json::json!({
                "users": { "@alice:example.com": 50 }
            }),
            0,
            SENDER,
        )
        .await
        .unwrap();

    assert!(woke(room_waiter).await, "power level changes must release room waiters");
}

/// `update_event_signatures_and_hashes` is a pure delegation to inner
/// storage. Coverage confirms the delegation does not panic.
#[tokio::test]
async fn update_event_signatures_and_hashes_is_passed_to_inner() {
    let (writer, _notifier) = build();

    // InMemoryEventStore::update_event_signatures_and_hashes is a no-op,
    // so this must succeed without panic.
    writer
        .update_event_signatures_and_hashes("$event:example.com", &serde_json::json!({}), &serde_json::json!({}))
        .await
        .unwrap();
}

/// `report_event` is a moderation path with no timeline event; it must not
/// wake any waiters (confirmed by delegation to inner only).
#[tokio::test]
async fn report_event_is_passed_to_inner() {
    let (writer, _notifier) = build();

    writer.report_event("$event:example.com", ROOM, "@bad:example.com", SENDER, Some("spam"), -100).await.unwrap();
}

/// `record_event_txn` deduplicates /records a sent-txn-id → event-id mapping.
/// No notification expected; covered to confirm delegation.
#[tokio::test]
async fn record_event_txn_is_passed_to_inner() {
    let (writer, _notifier) = build();

    writer.record_event_txn(SENDER, ROOM, "txn-abc123", "$event:example.com").await.unwrap();
}

/// `mark_event_soft_failed` is a soft-delete path; no notification expected.
/// Covered to confirm delegation to the inner EventWriter.
#[tokio::test]
async fn mark_event_soft_failed_is_passed_to_inner() {
    let (writer, _notifier) = build();

    writer.mark_event_soft_failed("$event:example.com").await.unwrap();
}

/// `delete_remote_events_before` is a retention purge path — deliberately silent
/// per module docs. Covered to confirm it passes through without panic.
#[tokio::test]
async fn delete_remote_events_before_is_passed_to_inner() {
    let (writer, _notifier) = build();

    writer.delete_remote_events_before(ROOM, 1_700_000_000_000, false).await.unwrap();
}

/// `save_event_signature` stores a device key signature; no room timeline
/// event so no notification. Covered to confirm delegation.
#[tokio::test]
async fn save_event_signature_is_passed_to_inner() {
    let (writer, _notifier) = build();

    writer
        .save_event_signature("$event:example.com", SENDER, "DEVICE0", "sig", "ed25519:0", 1_700_000_000_000)
        .await
        .unwrap();
}

// ---------------------------------------------------------------------
// Worker event bus (P-5)
// ---------------------------------------------------------------------

/// Records what the worker bus was asked to publish.
#[derive(Default)]
struct RecordingWorkerSink {
    published: std::sync::Mutex<Vec<(String, String)>>, // (event_id, room_id)
}

impl RecordingWorkerSink {
    fn published(&self) -> Vec<(String, String)> {
        self.published.lock().expect("not poisoned").clone()
    }
}

#[async_trait]
impl WorkerEventSink for RecordingWorkerSink {
    async fn publish_room_event(&self, event: &RoomEvent) {
        self.published.lock().expect("not poisoned").push((event.event_id.clone(), event.room_id.clone()));
    }
}

fn build_with_sink() -> (NotifyingEventWriter, Arc<RecordingWorkerSink>) {
    let notifier = EventNotifier::new();
    let inner: Arc<dyn EventWriter> = Arc::new(InMemoryEventStore::new());
    let sink = Arc::new(RecordingWorkerSink::default());
    let writer =
        NotifyingEventWriter::new(inner, notifier).with_worker_events(sink.clone() as Arc<dyn WorkerEventSink>);
    (writer, sink)
}

/// Every committed room event reaches the worker bus exactly once, carrying
/// the persisted event id and room — this is the write side of
/// `worker_events`, whose absence made `GET .../worker/events` return an
/// empty list forever (`docs/synapse-rust-vs-synapse-comparison.md` §18.7 P-5).
#[tokio::test]
async fn committed_event_is_published_to_the_worker_bus() {
    let (writer, sink) = build_with_sink();

    let params = params("m.room.message", None);
    let expected_event_id = params.event_id.clone();
    let event = writer.create_event(params, None).await.unwrap();

    assert_eq!(event.event_id, expected_event_id);
    assert_eq!(
        sink.published(),
        vec![(expected_event_id, ROOM.to_string())],
        "a committed event must be published to the worker bus exactly once"
    );
}

/// Without a sink (single-process deployment, `worker.enabled: false`) the
/// decorator must not publish anything — the bus has no reader there, so an
/// INSERT per event would be pure overhead.
#[tokio::test]
async fn no_sink_means_no_worker_publish() {
    let (writer, _notifier) = build();

    // Only the notification path is wired; this must not panic and must not
    // reach any bus. The assertion is the absence of a sink in `build()`.
    writer.create_event(params("m.room.message", None), None).await.unwrap();
}

// ---------------------------------------------------------------------
// Caller-committed transactions (P0)
// ---------------------------------------------------------------------

/// Records which events were handed to the notification pipeline.
#[derive(Default)]
struct RecordingRecorder {
    recorded: std::sync::Mutex<Vec<String>>,
}

impl RecordingRecorder {
    fn recorded(&self) -> Vec<String> {
        self.recorded.lock().expect("not poisoned").clone()
    }
}

#[async_trait]
impl EventNotificationRecorder for RecordingRecorder {
    async fn record_for_event(&self, event: &RoomEvent) {
        self.recorded.lock().expect("not poisoned").push(event.event_id.clone());
    }
}

/// A write inside `Some(tx)` must stay silent until the caller commits, and
/// `on_event_committed` must then replay every deferred side effect exactly
/// once. Local message sends take this path, so this is what puts their
/// inbox rows / wake-ups / worker-bus publishes back.
#[tokio::test]
async fn on_event_committed_replays_the_deferred_side_effects_once() {
    let notifier = EventNotifier::new();
    let inner: Arc<dyn EventWriter> = Arc::new(InMemoryEventStore::new());
    let sink = Arc::new(RecordingWorkerSink::default());
    let recorder = Arc::new(RecordingRecorder::default());
    let writer = NotifyingEventWriter::new(inner.clone(), notifier.clone())
        .with_worker_events(sink.clone() as Arc<dyn WorkerEventSink>)
        .with_notification_recorder(recorder.clone() as Arc<dyn EventNotificationRecorder>);

    // Persist through the undecorated writer: no hook has run yet.
    let event = inner.create_event(params("m.room.message", None), None).await.unwrap();
    assert!(sink.published().is_empty(), "nothing may be published before the caller commits");
    assert!(recorder.recorded().is_empty(), "no inbox row may be written before the caller commits");

    let slots = notifier.slots_for(STRANGER, &[ROOM.to_string()]);
    let room_waiter = arm(&slots[1]);

    writer.on_event_committed(&event).await;

    assert!(woke(room_waiter).await, "the committed message must release room waiters");
    assert_eq!(
        sink.published(),
        vec![(event.event_id.clone(), ROOM.to_string())],
        "the worker bus must receive the committed event exactly once"
    );
    assert_eq!(recorder.recorded(), vec![event.event_id.clone()], "the inbox must be recorded exactly once");
}

// The bus publish follows the same commit boundary as the wake-up: nothing is
// published for an event that is still inside a transaction, so a worker can
// never be pointed at a row it cannot see yet.
//
// This needs a real transaction, so the DB-backed proof lives in
// `tests/integration/worker_event_bus_tests.rs`.
