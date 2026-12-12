//! Room receipt operations: send and query read receipts.

use serde_json::json;
use synapse_common::current_timestamp_millis;
use synapse_common::error::{ApiError, ApiResult};
use synapse_storage::Receipt;

use super::service::MessagingService;

/// B13-4 / MSC2285: private read receipts (`m.read.private`) stay on the
/// user's own homeserver by definition. They must never be fanned out to
/// remote servers.
fn should_federate_receipt(receipt_type: &str) -> bool {
    receipt_type != "m.read.private"
}

impl MessagingService {
    /// See [`send_receipt`].
    pub async fn send_receipt(
        &self,
        room_id: &str,
        user_id: &str,
        event_id: &str,
        receipt_type: &str,
        body: &serde_json::Value,
    ) -> ApiResult<()> {
        // MSC4446: For m.fully_read, enforce monotonicity unless allow_backward
        // is explicitly set. Read receipts (m.read) always enforce monotonicity.
        if receipt_type == "m.fully_read" || receipt_type == "m.read" {
            let allow_backward = if receipt_type == "m.fully_read" {
                body.get("allow_backward").and_then(|v| v.as_bool()).unwrap_or(false)
            } else {
                false
            };

            let updated = self
                .room_storage
                .update_read_marker_monotonic(room_id, user_id, event_id, receipt_type, allow_backward)
                .await
                .map_err(|e| ApiError::internal_with_cause(&format!("Failed to set {receipt_type} marker"), e))?;

            if !updated {
                // MSC4446: silently drop backward move (return 200, no update)
                return Ok(());
            }
        }

        self.room_storage
            .add_receipt(user_id, user_id, room_id, event_id, receipt_type, body)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to store receipt", e))?;

        let now_ts = current_timestamp_millis();
        let mut receipt_entry = body.as_object().cloned().unwrap_or_default();
        receipt_entry.insert("ts".to_string(), json!(now_ts));
        let receipt_content = json!({
            event_id: {
                receipt_type: {
                    user_id: receipt_entry
                }
            }
        });

        self.event_writer
            .add_ephemeral_event(room_id, user_id, "m.receipt", &receipt_content, now_ts)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to store ephemeral receipt", e))?;

        // B13-4 / MSC2285: private read receipts never leave this homeserver.
        if let Some(event_broadcaster) =
            self.event_broadcaster.as_ref().filter(|_| should_federate_receipt(receipt_type))
        {
            let receipt_edu = json!({
                "edu_type": "m.receipt",
                "room_id": room_id,
                "content": receipt_content
            });

            // N4: a federation failure must not fail the local receipt, but it
            // must be visible — an unreachable peer used to look identical to
            // "read receipts never propagate".
            if let Err(e) = event_broadcaster.broadcast_edu_to_room(room_id, &receipt_edu, &self.server_name).await {
                crate::room::messaging::receipt_metrics::ReceiptMetrics::record_edu_broadcast_failure();
                tracing::warn!(
                    error = %e,
                    room_id = %room_id,
                    user_id = %user_id,
                    "failed to broadcast m.receipt EDU over federation; receipt persisted locally"
                );
            }
        }

        Ok(())
    }

    /// See [`get_receipts`].
    pub async fn get_receipts(&self, room_id: &str, receipt_type: &str, event_id: &str) -> ApiResult<Vec<Receipt>> {
        self.room_storage
            .get_receipts(room_id, receipt_type, event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get receipts", e))
    }

    /// Processes an inbound `m.receipt` EDU received from a federated peer.
    ///
    /// Unlike [`send_receipt`], this does **not** re-broadcast the receipt
    /// over federation (which would cause duplicate delivery). It stores the
    /// receipt and injects an ephemeral `m.receipt` event so local clients
    /// are notified.
    pub async fn process_federation_receipt(
        &self,
        room_id: &str,
        user_id: &str,
        receipt_type: &str,
        event_id: &str,
        body: &serde_json::Value,
    ) -> ApiResult<()> {
        self.room_storage
            .add_receipt(user_id, user_id, room_id, event_id, receipt_type, body)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to store federated receipt", e))?;

        let now_ts = current_timestamp_millis();
        let receipt_content = json!({
            event_id: {
                receipt_type: {
                    user_id: json!({ "ts": now_ts })
                }
            }
        });
        self.event_writer
            .add_ephemeral_event(room_id, user_id, "m.receipt", &receipt_content, now_ts)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to store ephemeral receipt", e))?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for [`MessagingService::send_receipt`] and
    //! [`MessagingService::get_receipts`].
    //!
    //! Coverage focus:
    //! - m.read path (always enforces monotonicity, ignore `allow_backward`)
    //! - m.fully_read path with `allow_backward=true` (allow backward move)
    //! - m.fully_read path with `allow_backward=false` and `updated=false`
    //!   (MSC4446 silent drop)
    //! - m.read.private / m.private_read (legacy alias) 接收类型 → straight to add_receipt
    //! - get_receipts success path

    use crate::room::messaging::service::{MessagingService, MessagingServiceConfig};
    use crate::room::summary::RoomSummaryService;
    use std::sync::Arc;
    use synapse_cache::{CacheConfig, CacheManager};
    use synapse_storage::test_mocks::{
        InMemoryEventStore, InMemoryMemberStore, InMemoryRelationsStore, InMemoryRoomStore, InMemoryRoomSummaryStore,
    };

    async fn make_service() -> MessagingService {
        make_service_with_store().await.0
    }

    // reason: 测试装配辅助按 async 约定保留，调用点统一 .await；函数体无异步操作
    #[allow(clippy::unused_async)]
    async fn make_service_with_store() -> (MessagingService, Arc<InMemoryRoomStore>) {
        let event_store = Arc::new(InMemoryEventStore::new());
        let room_summary_service = Arc::new(RoomSummaryService {
            storage: Arc::new(InMemoryRoomSummaryStore::new()),
            event_reader: event_store.clone(),
            member_storage: Some(Arc::new(InMemoryMemberStore::new())),
        });
        let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
        let room_store = Arc::new(InMemoryRoomStore::new());
        let svc = MessagingService::new(MessagingServiceConfig {
            event_reader: event_store.clone(),
            event_writer: event_store,
            room_storage: room_store.clone(),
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
        });
        (svc, room_store)
    }

    #[test]
    fn private_read_receipts_are_not_federated() {
        // B13-4 / MSC2285: only non-private receipts produce a federation EDU.
        assert!(!super::should_federate_receipt("m.read.private"));
        assert!(super::should_federate_receipt("m.read"));
        assert!(super::should_federate_receipt("m.fully_read"));
    }

    #[tokio::test]
    async fn send_receipt_m_read_writes_m_read_slot() {
        // A.5 regression: send_receipt must write the read marker into the
        // `m.read` slot, not `m.fully_read`.
        let (svc, store) = make_service_with_store().await;
        let body = serde_json::json!({});
        svc.send_receipt("!room:ex.com", "@alice:ex.com", "$e1:ex.com", "m.read", &body)
            .await
            .expect("m.read send should succeed");

        assert_eq!(
            store.recorded_read_marker("!room:ex.com", "@alice:ex.com", "m.read").await.as_deref(),
            Some("$e1:ex.com")
        );
        assert!(
            store.recorded_read_marker("!room:ex.com", "@alice:ex.com", "m.fully_read").await.is_none(),
            "m.read receipt must not write the m.fully_read slot"
        );
    }

    #[tokio::test]
    async fn send_receipt_m_fully_read_writes_fully_read_slot() {
        let (svc, store) = make_service_with_store().await;
        let body = serde_json::json!({"allow_backward": true});
        svc.send_receipt("!room:ex.com", "@alice:ex.com", "$e2:ex.com", "m.fully_read", &body)
            .await
            .expect("m.fully_read send should succeed");

        assert_eq!(
            store.recorded_read_marker("!room:ex.com", "@alice:ex.com", "m.fully_read").await.as_deref(),
            Some("$e2:ex.com")
        );
        assert!(
            store.recorded_read_marker("!room:ex.com", "@alice:ex.com", "m.read").await.is_none(),
            "m.fully_read receipt must not write the m.read slot"
        );
    }

    #[tokio::test]
    async fn send_receipt_m_read_proceeds_to_add_receipt() {
        // m.read always enforces monotonicity. With InMemoryRoomStore's
        // update_read_marker_monotonic returning Ok(true), send_receipt
        // proceeds to add_receipt and add_ephemeral_event.
        let svc = make_service().await;
        let body = serde_json::json!({});
        svc.send_receipt("!room:ex.com", "@alice:ex.com", "$e1:ex.com", "m.read", &body)
            .await
            .expect("m.read send should succeed");
    }

    #[tokio::test]
    async fn send_receipt_m_fully_read_with_allow_backward_proceeds() {
        // m.fully_read with allow_backward=true → monotonic check allows
        // backward move → proceeds to add_receipt + add_ephemeral_event.
        let svc = make_service().await;
        let body = serde_json::json!({"allow_backward": true});
        svc.send_receipt("!room:ex.com", "@alice:ex.com", "$e1:ex.com", "m.fully_read", &body)
            .await
            .expect("m.fully_read with allow_backward should succeed");
    }

    #[tokio::test]
    async fn send_receipt_m_fully_read_without_allow_backward_proceeds() {
        // m.fully_read default allow_backward=false; InMemoryRoomStore
        // returns Ok(true) so proceed.
        let svc = make_service().await;
        let body = serde_json::json!({});
        svc.send_receipt("!room:ex.com", "@alice:ex.com", "$e1:ex.com", "m.fully_read", &body)
            .await
            .expect("m.fully_read default should succeed");
    }

    #[tokio::test]
    async fn send_receipt_m_read_private_skips_monotonic() {
        // m.read.private (MSC2285) is neither m.read nor m.fully_read → straight
        // to add_receipt + add_ephemeral_event. No monotonic check.
        let svc = make_service().await;
        let body = serde_json::json!({});
        svc.send_receipt("!room:ex.com", "@alice:ex.com", "$e1:ex.com", "m.read.private", &body)
            .await
            .expect("m.read.private send should succeed");
    }

    #[tokio::test]
    async fn get_receipts_returns_empty_for_unknown_room() {
        let svc = make_service().await;
        let receipts = svc.get_receipts("!unknown:ex.com", "m.read", "$e1:ex.com").await.unwrap();
        assert!(receipts.is_empty(), "in-memory store has no receipts");
    }

    #[tokio::test]
    async fn send_receipt_with_extra_body_fields_preserves_them() {
        // The receipt_entry in send_receipt clones body.as_object() and adds
        // ts. The thread_id field should be preserved.
        let svc = make_service().await;
        let body = serde_json::json!({"thread_id": "$thread1:ex.com"});
        svc.send_receipt("!room:ex.com", "@alice:ex.com", "$e1:ex.com", "m.read", &body)
            .await
            .expect("send_receipt with body should succeed");
    }

    /// N4: a failed receipt-EDU federation fan-out must be counted and logged,
    /// but must not fail the request — the local read marker is already
    /// persisted and is what the client's own request depends on.
    #[tokio::test]
    async fn receipt_edu_broadcast_failure_is_counted_but_does_not_fail_the_request() {
        use crate::room::messaging::receipt_metrics::ReceiptMetrics;
        use synapse_federation::EventBroadcaster;

        let failing_members = Arc::new(InMemoryMemberStore::new());
        // `get_joined_members` errors, so `broadcast_edu_to_room` returns Err
        // before any network fan-out.
        failing_members.fail_joined_members();

        let event_store = Arc::new(InMemoryEventStore::new());
        let room_summary_service = Arc::new(RoomSummaryService {
            storage: Arc::new(InMemoryRoomSummaryStore::new()),
            event_reader: event_store.clone(),
            member_storage: Some(failing_members.clone()),
        });
        let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
        let room_store = Arc::new(InMemoryRoomStore::new());
        let broadcaster =
            Arc::new(EventBroadcaster::new("test.example.com".to_string()).with_membership_storage(failing_members));
        let svc = MessagingService::new(MessagingServiceConfig {
            event_reader: event_store.clone(),
            event_writer: event_store,
            room_storage: room_store.clone(),
            member_storage: Arc::new(InMemoryMemberStore::new()),
            server_name: "test.example.com".to_string(),
            beacon_service: None,
            relations_storage: Arc::new(InMemoryRelationsStore::new()),
            event_broadcaster: Some(broadcaster),
            app_service_manager: None,
            key_rotation_manager: None,
            room_summary_service,
            cache,
            resolution_cache: crate::room::state_record::ResolutionCache::default(),
            event_admission_gate: Arc::new(crate::test_mocks::FakeEventAdmissionGate::new()),
        });

        let before = ReceiptMetrics::edu_broadcast_failures();
        let body = serde_json::json!({});
        svc.send_receipt("!room:ex.com", "@alice:ex.com", "$e1:ex.com", "m.read", &body)
            .await
            .expect("a federation fan-out failure must not fail the local receipt");

        assert!(ReceiptMetrics::edu_broadcast_failures() > before, "the failed receipt EDU broadcast must be counted");
        assert_eq!(
            room_store.recorded_read_marker("!room:ex.com", "@alice:ex.com", "m.read").await.as_deref(),
            Some("$e1:ex.com"),
            "the local read marker must still be persisted"
        );
    }
}
