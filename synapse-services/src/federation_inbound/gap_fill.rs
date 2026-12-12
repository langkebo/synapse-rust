//! Best-effort backfill of missing `prev_events` for an inbound PDU.

use serde_json::json;

use synapse_common::ApiError;
use synapse_federation::client_api::FederationClientApi;

use crate::event::CreateEventParams;
use crate::federation_inbound::validation::origin_server_ts;
use crate::federation_inbound::InboundPduVerifier;
use crate::room::RoomService;

/// Everything [`fill_missing_prev_events`] needs for one PDU.
pub(crate) struct GapFillRequest<'a> {
    /// Room service providing event storage.
    pub room_service: &'a RoomService,
    /// Federation client used to ask the origin for the missing events.
    pub federation_client: &'a dyn FederationClientApi,
    /// Signature verifier applied to every fetched PDU.
    pub verifier: &'a dyn InboundPduVerifier,
    /// Room version of the referencing PDU.
    pub room_version: &'a str,
    /// Authenticated origin server.
    pub origin: &'a str,
    /// Room the referencing PDU belongs to.
    pub room_id: &'a str,
    /// `prev_events` referenced by the PDU.
    pub prev_events: &'a [String],
    /// Event id of the referencing PDU.
    pub event_id: &'a str,
    /// Request correlation id.
    pub request_id: &'a str,
    /// Transaction id.
    pub txn_id: &'a str,
}

/// Backfill `prev_events` that are absent locally by asking the origin server.
///
/// The origin is guaranteed to have these events because it just sent us their
/// child. This is the highest-ROI backfill trigger and covers the common case of
/// out-of-order delivery or missed transactions. Errors are logged but do not
/// block PDU persistence — the event graph will have a gap, but the PDU itself is
/// still stored. Only a failed local lookup of an already-stored event aborts
/// the transaction.
pub(crate) async fn fill_missing_prev_events(request: GapFillRequest<'_>) -> Result<(), ApiError> {
    let GapFillRequest {
        room_service,
        federation_client,
        verifier,
        room_version,
        origin,
        room_id,
        prev_events,
        event_id,
        request_id,
        txn_id,
    } = request;

    let Ok(missing) = room_service.messaging().find_missing_event_ids(prev_events).await else {
        return Ok(());
    };
    if missing.is_empty() {
        return Ok(());
    }

    ::tracing::debug!(
        request_id = %request_id,
        txn_id = %txn_id,
        origin = origin,
        event_id = %event_id,
        room_id = room_id,
        missing_count = missing.len(),
        "PDU references prev_events not in local DB; requesting gap fill from origin"
    );

    let latest_events = [event_id.to_string()];
    match federation_client.get_missing_events(origin, room_id, prev_events, &latest_events, 20, None).await {
        Ok(response) => {
            let Some(events) = response.get("events").and_then(|v| v.as_array()) else {
                return Ok(());
            };
            ::tracing::info!(
                request_id = %request_id,
                txn_id = %txn_id,
                origin = origin,
                room_id = room_id,
                fetched_count = events.len(),
                "Received missing events from origin"
            );
            for missing_pdu in events {
                // Best-effort persist: extract fields and store via
                // `create_event_with_graph` so the fetched events also persist
                // their prev_events.
                //
                // U-13: gap-fill PDUs have the same identity rule as transaction
                // PDUs. Previously this required a top-level `event_id`, so every
                // v3+ gap-fill event was silently skipped.
                let missing_event_id =
                    match synapse_common::event_id::resolve_received_event_id(room_version, missing_pdu) {
                        Ok(event_id) => event_id,
                        Err(error) => {
                            ::tracing::warn!(
                                target: "security_audit",
                                event = "federation_missing_event_id_unresolvable",
                                request_id = %request_id,
                                txn_id = %txn_id,
                                origin = origin,
                                room_version = %room_version,
                                error = %error,
                                "Gap-fill PDU has no derivable event ID — skipping"
                            );
                            continue;
                        }
                    };

                // Skip if already exists (race or duplicate). A DB read failure
                // must propagate instead of being treated as "not present".
                if gap_fill_already_persisted(room_service.messaging().get_event_record(&missing_event_id).await)? {
                    continue;
                }

                // N4: Verify PDU integrity before persisting. Missing events come
                // from a remote server and must be validated the same way as
                // transaction PDUs — a compromised peer could otherwise inject
                // forged events into the DAG.
                if let Err(e) = synapse_federation::signing::check_pdu_size_limits(missing_pdu) {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "federation_missing_event_size_exceeded",
                        request_id = %request_id,
                        txn_id = %txn_id,
                        origin = origin,
                        event_id = %missing_event_id,
                        error = %e,
                        "Missing event PDU exceeded size limits — skipping"
                    );
                    continue;
                }

                if let Err(e) = synapse_federation::signing::verify_event_content_hash(missing_pdu) {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "federation_missing_event_hash_mismatch",
                        request_id = %request_id,
                        txn_id = %txn_id,
                        origin = origin,
                        event_id = %missing_event_id,
                        error = %e,
                        "Missing event PDU content hash verification failed — skipping"
                    );
                    continue;
                }

                if let Err(e) = verifier.verify_pdu_signature(room_version, missing_pdu).await {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "federation_missing_event_signature_invalid",
                        request_id = %request_id,
                        txn_id = %txn_id,
                        origin = origin,
                        event_id = %missing_event_id,
                        error = %e,
                        "Missing event PDU sender signature verification failed — skipping"
                    );
                    continue;
                }

                let missing_room_id = missing_pdu.get("room_id").and_then(|v| v.as_str()).unwrap_or(room_id);
                let missing_user_id = missing_pdu.get("sender").and_then(|v| v.as_str()).unwrap_or("");
                let missing_event_type = missing_pdu.get("type").and_then(|v| v.as_str()).unwrap_or("m.room.message");
                let missing_content = missing_pdu.get("content").cloned().unwrap_or(json!({}));
                let missing_state_key = missing_pdu.get("state_key").and_then(|v| v.as_str()).map(String::from);
                // ERR-04：补齐链上的事件同样不允许用 0 兜底，缺失时间戳就跳过。
                let Some(missing_ost) = origin_server_ts(missing_pdu) else {
                    continue;
                };
                let missing_prev: Vec<String> = missing_pdu
                    .get("prev_events")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let missing_auth: Vec<String> = missing_pdu
                    .get("auth_events")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let missing_depth = missing_pdu.get("depth").and_then(|v| v.as_i64()).unwrap_or(0);

                let missing_params = CreateEventParams {
                    event_id: missing_event_id.clone(),
                    room_id: missing_room_id.to_string(),
                    user_id: missing_user_id.to_string(),
                    event_type: missing_event_type.to_string(),
                    content: missing_content,
                    state_key: missing_state_key,
                    origin_server_ts: missing_ost,
                    redacts: None,
                };
                if let Err(e) = room_service
                    .messaging()
                    .create_event_with_graph(missing_params, &missing_prev, &missing_auth, missing_depth, None)
                    .await
                {
                    ::tracing::warn!(
                        request_id = %request_id,
                        txn_id = %txn_id,
                        origin = origin,
                        event_id = %missing_event_id,
                        error = %e,
                        "Failed to persist gap-filled event"
                    );
                }
            }
        }
        Err(e) => {
            ::tracing::warn!(
                request_id = %request_id,
                txn_id = %txn_id,
                origin = origin,
                room_id = room_id,
                error = %e,
                "Failed to fetch missing events from origin; PDU will be persisted with a graph gap"
            );
        }
    }

    Ok(())
}

/// Returns whether a gap-fill PDU is already stored locally.
///
/// A database read failure must propagate instead of being treated as
/// "not present" (CLAUDE.md §踩过的坑: never swallow DB errors): the caller
/// would otherwise re-validate and re-insert an event that may already exist,
/// masking the real failure.
fn gap_fill_already_persisted<T>(lookup: Result<Option<T>, ApiError>) -> Result<bool, ApiError> {
    lookup.map(|existing| existing.is_some())
}

#[cfg(test)]
mod gap_fill_tests {
    use super::gap_fill_already_persisted;
    use synapse_common::ApiError;

    #[test]
    fn gap_fill_propagates_lookup_error() {
        let result = gap_fill_already_persisted::<()>(Err(ApiError::internal("db down".to_string())));
        assert!(result.is_err(), "DB 读取失败必须传播，不得被当作'事件不存在'");
    }

    #[test]
    fn gap_fill_detects_known_event() {
        assert!(gap_fill_already_persisted(Ok(Some(()))).expect("ok"));
    }

    #[test]
    fn gap_fill_detects_unknown_event() {
        assert!(!gap_fill_already_persisted::<()>(Ok(None)).expect("ok"));
    }
}
