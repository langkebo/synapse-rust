//! Best-effort backfill of missing `prev_events` for an inbound PDU.

use serde_json::json;

use synapse_common::{ApiError, Membership};
use synapse_federation::client_api::FederationClientApi;

use crate::auth::RoomAuth;
use crate::event::CreateEventParams;
use crate::federation_inbound::validation::origin_server_ts;
use crate::federation_inbound::InboundPduVerifier;
use crate::room::{space::SpaceService, RoomService};

/// Everything [`fill_missing_prev_events`] needs for one PDU.
pub struct GapFillRequest<'a> {
    /// Room service providing event storage.
    pub room_service: &'a RoomService,
    /// Space service enforcing creator-only invites for space rooms.
    pub space_service: &'a SpaceService,
    /// Room-level authorisation for gap-filled state/message events.
    pub room_auth: &'a dyn RoomAuth,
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

/// Validate the envelope of a gap-filled PDU and enforce room consistency.
///
/// Reuses [`validation::validate_inbound_transaction_pdu`](super::validation::validate_inbound_transaction_pdu)
/// so sender-domain, declared-origin and room-version-specific shape rules match
/// the normal transaction path; additionally rejects events whose `room_id`
/// differs from the room whose `prev_events` we asked to fill.
fn validate_gap_fill_envelope<'a>(
    origin: &str,
    pdu: &'a serde_json::Value,
    room_version: &str,
    event_id: &str,
    expected_room_id: &str,
) -> Result<(&'a str, &'a str, Option<&'a str>), ApiError> {
    let (pdu_room_id, sender, event_type, state_key) =
        super::validation::validate_inbound_transaction_pdu(origin, pdu, room_version, event_id)?;
    if pdu_room_id != expected_room_id {
        return Err(ApiError::forbidden(format!(
            "Gap-fill event room_id '{}' does not match requested room '{}'",
            pdu_room_id, expected_room_id
        )));
    }
    Ok((sender, event_type, state_key))
}

/// The backfilled event fields that authorization inspects.
struct GapFillEvent<'a> {
    sender: &'a str,
    event_type: &'a str,
    state_key: Option<&'a str>,
    content: &'a serde_json::Value,
    redacts_target: Option<&'a str>,
}

/// Apply the same origin/ACL, membership/power and state-write checks the normal
/// inbound pipeline performs, plus message/member power checks for backfilled events.
async fn authorize_gap_fill_event(
    room_service: &RoomService,
    space_service: &SpaceService,
    room_auth: &dyn RoomAuth,
    origin: &str,
    room_id: &str,
    event: GapFillEvent<'_>,
) -> Result<(), ApiError> {
    let GapFillEvent { sender, event_type, state_key, content, redacts_target } = event;
    super::visibility::ensure_origin_in_room(room_service, room_id, origin).await?;

    if event_type == "m.room.member" {
        let membership = match content.get("membership").and_then(|v| v.as_str()) {
            Some(raw) => raw.parse::<Membership>().map_err(|_| {
                ApiError::bad_request("Gap-fill m.room.member event has invalid membership".to_string())
            })?,
            None => {
                return Err(ApiError::bad_request("Gap-fill m.room.member event is missing membership".to_string()));
            }
        };
        if membership == Membership::Invite {
            space_service.authorize_space_room_invite(room_id, sender).await?;
        }
        let target = state_key.unwrap_or(sender);
        room_service.membership().authorize_inbound_member_transition(room_id, sender, target, membership).await?;
    } else if state_key.is_some() {
        room_auth.verify_state_event_write(room_id, sender, event_type).await?;
        if event_type == "m.room.power_levels" {
            room_auth.verify_power_levels_change(room_id, sender, content).await?;
        }
    } else {
        room_auth.verify_message_event_write(room_id, sender, event_type).await?;
    }

    if event_type == "m.room.redaction" {
        let target_id = redacts_target
            .ok_or_else(|| ApiError::bad_request("Gap-fill redaction event is missing target event id".to_string()))?;
        let target_sender = match room_service.messaging().get_event_by_id(target_id).await? {
            Some(target) => {
                if target.room_id != room_id {
                    return Err(ApiError::forbidden("Gap-fill redaction target belongs to another room".to_string()));
                }
                if target.state_key.is_some() && target.user_id != sender {
                    room_auth.verify_state_event_write(room_id, sender, &target.event_type).await?;
                }
                target.user_id
            }
            None => String::new(),
        };
        room_auth.can_redact_event(room_id, sender, &target_sender).await?;
    }

    Ok(())
}

/// Backfill `prev_events` that are absent locally by asking the origin server.
///
/// The origin is guaranteed to have these events because it just sent us their
/// child. This is the highest-ROI backfill trigger and covers the common case of
/// out-of-order delivery or missed transactions. Errors are logged but do not
/// block PDU persistence — the event graph will have a gap, but the PDU itself is
/// still stored. Only a failed local lookup of an already-stored event aborts
/// the transaction.
pub async fn fill_missing_prev_events(request: GapFillRequest<'_>) -> Result<(), ApiError> {
    let GapFillRequest {
        room_service,
        space_service,
        room_auth,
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
            // 两阶段处理：先校验整批，任一事件不合法则整批拒绝（不落库任何一条），
            // 全部通过后再统一持久化，避免恶意/损坏批次中的合法前缀污染房间状态。
            let mut validated = Vec::new();
            for missing_pdu in events {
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
                                "Gap-fill PDU has no derivable event ID — rejecting batch"
                            );
                            return Ok(());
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
                        "Missing event PDU exceeded size limits — rejecting batch"
                    );
                    return Ok(());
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
                        "Missing event PDU content hash verification failed — rejecting batch"
                    );
                    return Ok(());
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
                        "Missing event PDU sender signature verification failed — rejecting batch"
                    );
                    return Ok(());
                }

                let (missing_user_id, missing_event_type, missing_state_key) =
                    match validate_gap_fill_envelope(origin, missing_pdu, room_version, &missing_event_id, room_id) {
                        Ok(validated) => validated,
                        Err(error) => {
                            ::tracing::warn!(
                                target: "security_audit",
                                event = "federation_missing_event_envelope_invalid",
                                request_id = %request_id,
                                txn_id = %txn_id,
                                origin = origin,
                                room_id = room_id,
                                event_id = %missing_event_id,
                                error = %error,
                                "Gap-fill PDU failed room/sender/origin validation — rejecting batch"
                            );
                            return Ok(());
                        }
                    };
                let missing_content = missing_pdu.get("content").cloned().unwrap_or_else(|| json!({}));
                // ERR-04：补齐链上的事件同样不允许用 0 兜底，缺失时间戳就跳过。
                let Some(missing_ost) = origin_server_ts(missing_pdu) else {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "federation_missing_event_timestamp_missing",
                        request_id = %request_id,
                        txn_id = %txn_id,
                        origin = origin,
                        event_id = %missing_event_id,
                        "Gap-fill PDU missing origin_server_ts — rejecting batch"
                    );
                    return Ok(());
                };

                let event = GapFillEvent {
                    sender: missing_user_id,
                    event_type: missing_event_type,
                    state_key: missing_state_key,
                    content: &missing_content,
                    redacts_target: synapse_common::redaction::extract_redacts(missing_pdu),
                };
                if let Err(error) =
                    authorize_gap_fill_event(room_service, space_service, room_auth, origin, room_id, event).await
                {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = "federation_missing_event_authorization_failed",
                        request_id = %request_id,
                        txn_id = %txn_id,
                        origin = origin,
                        room_id = room_id,
                        sender = missing_user_id,
                        event_type = missing_event_type,
                        event_id = %missing_event_id,
                        error = %error,
                        "Gap-fill PDU failed origin/ACL/membership/power authorization — rejecting batch"
                    );
                    return Ok(());
                }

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
                if let Err(rejection) = super::auth_chain::check_room_version_auth(
                    room_service,
                    room_version,
                    room_id,
                    missing_event_type,
                    &missing_content,
                    &missing_auth,
                )
                .await
                {
                    ::tracing::warn!(
                        target: "security_audit",
                        event = rejection.log_event,
                        request_id = %request_id,
                        txn_id = %txn_id,
                        origin = origin,
                        room_id = room_id,
                        event_id = %missing_event_id,
                        error = %rejection.detail,
                        "{}",
                        rejection.log_message
                    );
                    return Ok(());
                }
                let missing_depth = missing_pdu.get("depth").and_then(|v| v.as_i64()).unwrap_or(0);
                validated.push((
                    CreateEventParams {
                        event_id: missing_event_id.clone(),
                        room_id: room_id.to_string(),
                        user_id: missing_user_id.to_string(),
                        event_type: missing_event_type.to_string(),
                        content: missing_content,
                        state_key: missing_state_key.map(String::from),
                        origin_server_ts: missing_ost,
                        redacts: None,
                    },
                    missing_prev,
                    missing_auth,
                    missing_depth,
                ));
            }
            for (missing_params, missing_prev, missing_auth, missing_depth) in validated {
                let missing_event_id = missing_params.event_id.clone();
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
    use super::{gap_fill_already_persisted, validate_gap_fill_envelope};
    use serde_json::json;
    use synapse_common::ApiError;

    fn valid_gap_fill_pdu() -> serde_json::Value {
        json!({
            "room_id": "!room:remote.example",
            "sender": "@alice:remote.example",
            "origin": "remote.example",
            "type": "m.room.topic",
            "state_key": "",
            "content": { "topic": "backfilled" },
        })
    }

    #[test]
    fn gap_fill_envelope_rejects_room_mismatch() {
        let pdu = valid_gap_fill_pdu();
        let error = validate_gap_fill_envelope("remote.example", &pdu, "11", "$missing_event", "!other:remote.example")
            .expect_err("缺失事件的 room_id 与请求房间不一致必须拒绝");
        assert!(error.to_string().contains("does not match requested room"), "unexpected error: {error}");
    }

    #[test]
    fn gap_fill_envelope_rejects_sender_from_other_origin() {
        let mut pdu = valid_gap_fill_pdu();
        pdu["sender"] = json!("@mallory:evil.example");
        let error = validate_gap_fill_envelope("remote.example", &pdu, "11", "$missing_event", "!room:remote.example")
            .expect_err("发送者域与 origin 不一致必须拒绝");
        assert!(error.to_string().contains("does not match authenticated origin"), "unexpected error: {error}");
    }

    #[test]
    fn gap_fill_envelope_rejects_declared_origin_mismatch() {
        let mut pdu = valid_gap_fill_pdu();
        pdu["origin"] = json!("other.example");
        let error = validate_gap_fill_envelope("remote.example", &pdu, "11", "$missing_event", "!room:remote.example")
            .expect_err("PDU 声明 origin 与认证 origin 不一致必须拒绝");
        assert!(error.to_string().contains("does not match authenticated"), "unexpected error: {error}");
    }

    #[test]
    fn gap_fill_envelope_accepts_matching_room_and_sender() {
        let pdu = valid_gap_fill_pdu();
        let (sender, event_type, state_key) =
            validate_gap_fill_envelope("remote.example", &pdu, "11", "$missing_event", "!room:remote.example")
                .expect("同房间且发送者域匹配的缺失事件应通过信封校验");
        assert_eq!(sender, "@alice:remote.example");
        assert_eq!(event_type, "m.room.topic");
        assert_eq!(state_key, Some(""));
    }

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
