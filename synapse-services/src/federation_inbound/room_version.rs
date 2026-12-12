//! Room-version resolution for inbound PDUs.

use serde_json::Value;

use crate::room::RoomService;

/// Resolve the room version an inbound PDU must be processed under.
///
/// There is deliberately **no default**: the version selects the redaction rules
/// used for the reference hash (v3+) and for the signature material, so guessing
/// one would either reject valid events or accept invalid ones.
///
/// Sources, in order:
/// 1. an `m.room.create` PDU states its own version in `content.room_version`
///    (current spec) or the legacy top-level `room_version` — needed because the
///    room row does not exist yet when the create event arrives;
/// 2. otherwise the locally recorded version for the PDU's `room_id`.
pub(crate) async fn resolve(room_service: &RoomService, pdu: &Value) -> Result<String, String> {
    if pdu.get("type").and_then(Value::as_str) == Some("m.room.create") {
        if let Some(version) = pdu.get("content").and_then(|c| c.get("room_version")).and_then(Value::as_str) {
            return Ok(version.to_string());
        }
        if let Some(version) = pdu.get("room_version").and_then(Value::as_str) {
            return Ok(version.to_string());
        }
    }

    let room_id = pdu.get("room_id").and_then(Value::as_str).ok_or_else(|| "PDU has no room_id".to_string())?;
    match room_service.state().get_room_version(room_id).await {
        Ok(Some(version)) => Ok(version),
        Ok(None) => Err(format!("no room version recorded for {room_id}")),
        Err(error) => Err(format!("failed to read room version for {room_id}: {error}")),
    }
}
