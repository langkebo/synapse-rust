//! Inbound PDU envelope validation for federation transactions.
//!
//! Extracted from `transaction.rs` so the monolithic `send_transaction` handler
//! stays within the file-size ratchet (see ARC-01).

use serde_json::Value;
use synapse_common::*;

/// `room_id` is owned because a v12+ `m.room.create` PDU carries none: the
/// receiver derives it from the event id (MSC4291).
pub(crate) type PduValidationResult<'a> = Result<(String, &'a str, &'a str, Option<&'a str>), ApiError>;

/// Validates one inbound PDU's envelope and resolves the room it belongs to.
///
/// `room_version` and `event_id` are supplied by the caller, which has already
/// resolved both (the version from the PDU itself, the id as the reference hash
/// the sender computed). They are needed here for the v12+ create-event shape:
///
/// * **rule 1.2 (MSC4291)**: an `m.room.create` event in room version 12+ must
///   **not** carry a top-level `room_id` — the room id *is* that event's id with
///   the sigil swapped, so stating one is either redundant or a forgery;
/// * when such a PDU correctly omits it, the room id is derived here.
///
/// Below v12 nothing changes: `room_id` is required, as it always was.
pub(crate) fn validate_inbound_transaction_pdu<'a>(
    authenticated_origin: &str,
    pdu: &'a Value,
    room_version: &str,
    event_id: &str,
) -> PduValidationResult<'a> {
    let sender = pdu
        .get("sender")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("Missing sender in inbound PDU".to_string()))?;
    let event_type = pdu
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::bad_request("Missing type in inbound PDU".to_string()))?;
    let state_key = pdu.get("state_key").and_then(|v| v.as_str());

    let carried_room_id = pdu.get("room_id").and_then(|v| v.as_str());
    let v12_create =
        event_type == "m.room.create" && synapse_common::room_versions::room_version_at_least(room_version, 12);
    let room_id = if v12_create {
        if carried_room_id.is_some() {
            return Err(ApiError::bad_request(
                "room v12+ m.room.create must not carry a room_id (MSC4291 rule 1.2)".to_string(),
            ));
        }
        synapse_common::room_id::room_id_from_create_event_id(event_id)
            .map_err(|e| ApiError::bad_request(format!("cannot derive the room id from the create event: {e}")))?
    } else {
        carried_room_id.ok_or_else(|| ApiError::bad_request("Missing room_id in inbound PDU".to_string()))?.to_string()
    };

    if super::super::sender_server_name(sender) != Some(authenticated_origin) {
        return Err(ApiError::forbidden("Federation PDU sender does not match authenticated origin".to_string()));
    }

    if let Some(event_origin) = pdu.get("origin").and_then(|v| v.as_str()) {
        super::super::validate_federation_origin(authenticated_origin, Some(event_origin))?;
    }

    Ok((room_id, sender, event_type, state_key))
}

/// Best-effort label for an inbound PDU in a per-PDU error entry.
///
/// v3+ PDUs carry no `event_id`, so an entry that has to report an error before
/// the ID is derivable cannot name the event; the response shape keeps the key
/// present with an explicit marker rather than inventing an ID.
pub(crate) fn carried_event_id_label(pdu: &Value) -> String {
    pdu.get("event_id").and_then(Value::as_str).unwrap_or("<underivable>").to_string()
}

/// ERR-04：`origin_server_ts` 是 PDU 必填字段。缺失时不能按 0 处理——0 会让该事件
/// 在时间线排序和按时间查询里排到最前。返回 `None` 表示该 PDU 应被逐条拒绝。
pub(crate) fn origin_server_ts(pdu: &Value) -> Option<i64> {
    pdu.get("origin_server_ts").and_then(Value::as_i64)
}
