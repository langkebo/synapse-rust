//! Wake-up decorator around [`EventWriter`].
//!
//! # Why this exists
//!
//! Sliding-sync clients park in a long-poll for up to 30 seconds when a sync
//! produces no data (see `sliding_sync_service`). Parking is only correct if
//! *every* write path releases the parked waiters; a write that forgets to
//! notify turns into a user-visible delay of up to the full poll timeout.
//!
//! Sprinkling `notify_room()` calls across the ~15 mutating HTTP handlers is
//! not a durable answer — each new handler is one forgotten call away from
//! reintroducing the bug, and nothing in the type system flags the omission.
//!
//! Instead we wrap the storage-layer writer. Every service (messaging,
//! membership, lifecycle, moderation, federation backfill) persists through
//! `Arc<dyn EventWriter>`, so decorating that one trait object at the single
//! wiring site covers all of them, including handlers that do not exist yet.
//!
//! # Transaction safety
//!
//! `create_event` accepts an optional transaction. When a caller passes
//! `Some(tx)` the row is not committed yet, so waking a waiter would be
//! actively harmful: the waiter re-reads the database, cannot see the
//! uncommitted event, and returns an empty response. We therefore only notify
//! on the auto-commit path (`tx.is_none()`). Callers that batch events inside a
//! transaction (room creation) are responsible for notifying after commit; the
//! local message path does so through [`EventWriter::on_event_committed`].
//!
//! # Known gaps
//!
//! - `delete_remote_events_before` is a retention/purge path; it is not latency
//!   sensitive and is deliberately silent.
//!
//! That gap degrades to "picked up within the poll timeout", never to a lost
//! update, because waiters always re-read the database when they wake.

use std::sync::Arc;

use synapse_storage::event::{EventWriter, RoomEvent};

use crate::event_notifier::EventNotifier;
use crate::notification_pipeline::EventNotificationRecorder;
use crate::worker::WorkerEventSink;

mod impls;

#[cfg(all(test, feature = "test-utils"))]
mod tests;

/// Decorates an [`EventWriter`], publishing a wake-up after each successful
/// write so that long-polling sliding-sync clients return immediately.
///
/// Optionally also publishes the persisted event to the **worker event bus** —
/// see [`NotifyingEventWriter::with_worker_events`].
pub struct NotifyingEventWriter {
    inner: Arc<dyn EventWriter>,
    notifier: EventNotifier,
    /// Worker event bus sink.
    ///
    /// `None` in single-process deployments (`worker.enabled: false`), where the
    /// bus has no reader and publishing would cost one INSERT per room event for
    /// nothing.
    worker_events: Option<Arc<dyn WorkerEventSink>>,
    /// Records `/notifications` inbox rows for committed message events (D16).
    ///
    /// `None` in tests and in deployments that only care about waking sync
    /// waiters. Unlike delivery, recording does not depend on a pusher existing:
    /// an inbox row is durable state.
    notification_recorder: Option<Arc<dyn EventNotificationRecorder>>,
}

impl NotifyingEventWriter {
    /// Wraps `inner`, routing wake-ups through `notifier`.
    pub fn new(inner: Arc<dyn EventWriter>, notifier: EventNotifier) -> Self {
        Self { inner, notifier, worker_events: None, notification_recorder: None }
    }

    /// Also records notification-inbox rows for committed message events.
    ///
    /// See [`crate::notification_pipeline`] for what counts as notifiable and
    /// which members are suppressed.
    pub fn with_notification_recorder(mut self, recorder: Arc<dyn EventNotificationRecorder>) -> Self {
        self.notification_recorder = Some(recorder);
        self
    }

    /// Also publishes each persisted event to `sink` (the worker event bus).
    ///
    /// Wired only when the deployment runs in worker mode; see
    /// [`crate::worker::event_sink`] for the delivery contract.
    pub fn with_worker_events(mut self, sink: Arc<dyn WorkerEventSink>) -> Self {
        self.worker_events = Some(sink);
        self
    }

    /// Publishes the wake-up for a freshly persisted event.
    ///
    /// Beyond the room slot we also poke the *target* user of an
    /// `m.room.member` event. An invited user has not joined the room yet, so
    /// they are not subscribed to the room slot and a room-only notification
    /// would never reach them — their invite would sit unseen until the poll
    /// timed out.
    fn publish(&self, room_id: &str, event_type: &str, state_key: Option<&str>) {
        self.notifier.notify_room(room_id);

        if event_type == "m.room.member" {
            if let Some(target) = state_key {
                if !target.is_empty() {
                    self.notifier.notify_user(target);
                }
            }
        }
    }

    /// Post-commit side effects for an auto-committed write: wake sync waiters,
    /// hand the event to the worker bus, and record notification-inbox rows.
    ///
    /// Outliers do not go through here — they are historical/backfill events and
    /// must not produce inbox rows.
    async fn after_commit(&self, event: &RoomEvent, room_id: &str, event_type: &str, state_key: Option<&str>) {
        self.publish(room_id, event_type, state_key);

        // Worker-mode only; `None` means the bus has no reader (see the field doc).
        if let Some(sink) = self.worker_events.as_ref() {
            sink.publish_room_event(event).await;
        }

        if let Some(recorder) = self.notification_recorder.as_ref() {
            recorder.record_for_event(event).await;
        }
    }
}

impl std::fmt::Debug for NotifyingEventWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotifyingEventWriter").finish_non_exhaustive()
    }
}
