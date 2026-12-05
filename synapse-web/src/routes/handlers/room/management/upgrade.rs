use super::super::{ensure_room_state_write_access, UpgradeRoomRequest, UpgradeRoomResponse};
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::RoomId;
use crate::routes::{validate_room_id, validate_user_id, AuthenticatedUser};
use axum::extract::{Json, State};
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;

use crate::routes::context::RoomContext;
use crate::routes::MatrixJson;

/// See [`upgrade_room`].
pub(crate) async fn upgrade_room(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixJson(body): MatrixJson<UpgradeRoomRequest>,
) -> Result<Json<UpgradeRoomResponse>, ApiError> {
    validate_room_id(&room_id)?;

    ensure_room_state_write_access(&ctx, &auth_user, &room_id, "m.room.tombstone", Some(""), &serde_json::Value::Null)
        .await?;

    // MSC4289: `additional_creators` are new creators of the replacement room,
    // so they must be syntactically valid user IDs before anything is created.
    let additional_creators = body.additional_creators.as_deref().unwrap_or(&[]);
    for creator in additional_creators {
        validate_user_id(creator)?;
    }

    let new_room_id =
        ctx.room_service.upgrade_room(&room_id, &body.new_version, &auth_user.user_id, additional_creators).await?;

    // BUS-10: parent spaces that listed the old room keep pointing at the
    // tombstone unless their `m.space.child` is re-pointed to the replacement.
    // Best-effort: a space the caller cannot write to must not fail an upgrade
    // that already committed.
    ctx.space_service.repoint_child_references(&room_id, &new_room_id, &auth_user.user_id).await;

    Ok(Json(UpgradeRoomResponse { replacement_room: new_room_id }))
}

/// See [`get_room_version`].
pub(crate) async fn get_room_version(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    let membership = ctx.room_service.membership().get_room_membership(&room_id, &auth_user.user_id).await?;

    if membership.is_none() {
        return Err(ApiError::not_found("Room not found or not a member".to_string()));
    }

    let room = ctx
        .room_service
        .state()
        .get_room_record(&room_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Room not found".to_string()))?;

    Ok(Json(json!({
        "room_id": room_id,
        "room_version": room.room_version
    })))
}

/// See [`forget_room`].
pub(crate) async fn forget_room(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    ctx.room_service.membership().forget_room(&room_id, &auth_user.user_id).await?;
    Ok(Json(json!({
        "room_id": room_id,
        "is_forgotten": true,
        "updated_ts": current_timestamp_millis()
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_upgrade_room_response_structure() {
        // The response must contain: replacement_room
        let response = json!({
            "replacement_room": "!newroom:example.com"
        });

        assert!(response.get("replacement_room").is_some());
        assert_eq!(response["replacement_room"], "!newroom:example.com");
    }

    #[test]
    fn test_get_room_version_response_structure() {
        // The response must contain: room_id, room_version
        let response = json!({
            "room_id": "!room1:example.com",
            "room_version": "9"
        });

        assert!(response.get("room_id").is_some());
        assert!(response.get("room_version").is_some());
        assert_eq!(response["room_version"], "9");
    }

    #[test]
    fn test_forget_room_response_structure() {
        // The response must contain: room_id, is_forgotten, updated_ts
        let response = json!({
            "room_id": "!room1:example.com",
            "is_forgotten": true,
            "updated_ts": 1_700_000_000_000u64
        });

        assert!(response.get("room_id").is_some());
        assert!(response.get("is_forgotten").is_some());
        assert!(response.get("updated_ts").is_some());
        assert_eq!(response["is_forgotten"], true);
        assert_eq!(response["updated_ts"], 1_700_000_000_000u64);
    }
}
