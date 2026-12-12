//! Room visibility checks shared by inbound federation handlers.

use synapse_common::{ApiError, ApiResult};

use crate::room::RoomService;

/// Check whether the origin server has a joined member in `room_id` and is
/// allowed by the room's server ACL.
///
/// Returns `M_NOT_FOUND` with a neutral message when the origin is not a member:
/// stating that the room exists but the origin lacks membership would be an
/// existence oracle.
pub async fn ensure_origin_in_room(room_service: &RoomService, room_id: &str, origin: &str) -> ApiResult<()> {
    let joined_members = room_service.membership().get_room_members_by_membership(room_id, "join").await?;

    if joined_members.iter().any(|member| synapse_common::types::mxid_server_name(&member.user_id) == Some(origin)) {
        // Server is in the room — now check room-level server ACL
        check_room_server_acl(room_service, room_id, origin).await?;
        return Ok(());
    }

    Err(ApiError::not_found("Room not found".to_string()))
}

/// Check whether `origin` is allowed by the room's `m.room.server_acl` policy.
///
/// No ACL event means every server is allowed. A malformed ACL fails closed.
pub async fn check_room_server_acl(room_service: &RoomService, room_id: &str, origin: &str) -> ApiResult<()> {
    let acl_events = room_service.messaging().get_state_events_by_type(room_id, "m.room.server_acl").await?;

    let Some(acl_event) = acl_events.first() else {
        // No ACL event exists — all servers are allowed
        return Ok(());
    };

    let Some(acl_content) = acl_event.get("content") else {
        ::tracing::warn!(
            room_id = %room_id, origin = %origin,
            "m.room.server_acl event has no content, denying request (fail-closed)"
        );
        return Err(ApiError::forbidden(format!(
            "Room '{}' has a malformed ACL event (missing content), request denied",
            room_id
        )));
    };

    let Some(acl) = synapse_federation::ServerAclContent::from_value(acl_content) else {
        ::tracing::warn!(
            room_id = %room_id, origin = %origin,
            "Failed to parse m.room.server_acl content, denying request (fail-closed)"
        );
        return Err(ApiError::forbidden(format!(
            "Room '{}' has a malformed ACL event (unparseable content), request denied",
            room_id
        )));
    };

    if !acl.is_server_allowed(origin) {
        return Err(ApiError::forbidden(format!("Server '{}' is denied by room ACL for room '{}'", origin, room_id)));
    }

    Ok(())
}
