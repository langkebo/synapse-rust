//! Inbound PDU envelope validation for federation transactions.
//!
//! Extracted from `synapse-web` together with the rest of the pipeline (audit
//! `ARC-01`).

use serde_json::Value;
use synapse_common::ApiError;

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

    if synapse_common::types::mxid_server_name(sender) != Some(authenticated_origin) {
        return Err(ApiError::forbidden("Federation PDU sender does not match authenticated origin".to_string()));
    }

    if let Some(event_origin) = pdu.get("origin").and_then(|v| v.as_str()) {
        validate_declared_origin(authenticated_origin, Some(event_origin))?;
    }

    Ok((room_id, sender, event_type, state_key))
}

/// The declared `origin` inside a PDU must match the authenticated transport
/// origin; otherwise a peer could relay another server's event under its own
/// envelope.
fn validate_declared_origin(authenticated_origin: &str, declared_origin: Option<&str>) -> Result<(), ApiError> {
    let declared_origin = declared_origin.ok_or_else(|| ApiError::bad_request("Origin required".to_string()))?;

    if declared_origin != authenticated_origin {
        return Err(ApiError::forbidden("Federation origin does not match authenticated request".to_string()));
    }

    Ok(())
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

#[cfg(test)]
mod v12_create_shape_tests {
    use super::validate_inbound_transaction_pdu;
    use serde_json::json;

    /// `$` + 43 unpadded URL-safe Base64 characters (a v3+ reference hash).
    const CREATE_EVENT_ID: &str = "$31hneApxJ_1o-63DmFrpeqnkFfWppnzWso1JvH3ogLM";
    /// The MSC4291 room id derived from it.
    const DERIVED_ROOM_ID: &str = "!31hneApxJ_1o-63DmFrpeqnkFfWppnzWso1JvH3ogLM";

    fn create_pdu(room_id: Option<&str>) -> serde_json::Value {
        let mut pdu = json!({
            "type": "m.room.create",
            "sender": "@alice:remote.example",
            "origin": "remote.example",
            "content": {"creator": "@alice:remote.example", "room_version": "12"},
            "state_key": "",
        });
        if let Some(room_id) = room_id {
            pdu["room_id"] = json!(room_id);
        }
        pdu
    }

    /// Rule 1.2: carrying `room_id` on a v12 create event is a rejection — the
    /// id is implied by the event's own id, so stating one is either redundant
    /// or an attempt to place the room somewhere else.
    #[test]
    fn v12_create_carrying_room_id_is_rejected() {
        let pdu = create_pdu(Some(DERIVED_ROOM_ID));
        let error = validate_inbound_transaction_pdu("remote.example", &pdu, "12", CREATE_EVENT_ID)
            .expect_err("rule 1.2 must reject a v12 create carrying room_id");
        assert!(error.to_string().contains("rule 1.2"), "unexpected error: {error}");
    }

    /// The room identity is taken from the event id, not guessed.
    #[test]
    fn v12_create_without_room_id_derives_it_from_the_event_id() {
        let pdu = create_pdu(None);
        let (room_id, sender, event_type, state_key) =
            validate_inbound_transaction_pdu("remote.example", &pdu, "12", CREATE_EVENT_ID).expect("must be accepted");
        assert_eq!(room_id, DERIVED_ROOM_ID);
        assert_eq!(sender, "@alice:remote.example");
        assert_eq!(event_type, "m.room.create");
        assert_eq!(state_key, Some(""));
    }

    /// A non-create v12 event still **must** carry `room_id`.
    #[test]
    fn v12_non_create_without_room_id_is_rejected() {
        let pdu = json!({
            "type": "m.room.message",
            "sender": "@alice:remote.example",
            "content": {"body": "hi"},
        });
        let error = validate_inbound_transaction_pdu("remote.example", &pdu, "12", "$some:event")
            .expect_err("a v12 non-create PDU without room_id must be rejected");
        assert!(error.to_string().contains("Missing room_id"), "unexpected error: {error}");
    }

    /// Below v12 the create event is an ordinary event: `room_id` is required and
    /// no derivation happens.
    #[test]
    fn pre_v12_create_still_requires_room_id() {
        let pdu = create_pdu(None);
        let error = validate_inbound_transaction_pdu("remote.example", &pdu, "11", "$legacy:remote.example")
            .expect_err("v11 create must still require room_id");
        assert!(error.to_string().contains("Missing room_id"), "unexpected error: {error}");

        let with_room = create_pdu(Some("!legacy:remote.example"));
        let (room_id, _, _, _) =
            validate_inbound_transaction_pdu("remote.example", &with_room, "11", "$legacy:remote.example")
                .expect("v11 create with room_id is accepted");
        assert_eq!(room_id, "!legacy:remote.example");
    }

    /// The sender/origin check is unchanged and still runs after the shape rules.
    #[test]
    fn sender_must_match_the_authenticated_origin() {
        let pdu = create_pdu(None);
        let error = validate_inbound_transaction_pdu("other.example", &pdu, "12", CREATE_EVENT_ID)
            .expect_err("a sender from another server must be rejected");
        assert!(error.to_string().contains("does not match authenticated origin"), "unexpected error: {error}");
    }
}
