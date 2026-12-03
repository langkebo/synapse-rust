use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::{RoomId, UserId};
use crate::routes::{validate_room_id, validate_user_id, AuthenticatedUser};
use axum::extract::{Json, State};
use serde_json::{json, Value};
use synapse_common::ApiError;

use crate::routes::context::RoomContext;

#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct MutualRoomsQuery {
    pub(crate) user_id: Option<String>,
    pub(crate) limit: Option<String>,
    pub(crate) from: Option<String>,
    pub(crate) batch_token: Option<String>,
}

/// See [`get_room_info`].
pub(crate) async fn get_room_info(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    let user_id = &auth_user.user_id;

    let membership = ctx.room_service.membership().get_room_membership(&room_id, user_id).await?;

    if membership.is_none() {
        return Err(ApiError::not_found("Room not found or not a member".to_string()));
    }

    let room = ctx
        .room_service
        .state()
        .get_room_record(&room_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Room not found".to_string()))?;

    let summary = ctx.room_summary_service.get_summary(&room_id).await.ok().flatten();
    let invited_members_count = ctx.room_service.membership().get_invited_members_count(&room_id).await?;

    let guest_can_join = ctx
        .room_service
        .messaging()
        .get_state_events_by_type(&room_id, "m.room.guest_access")
        .await
        .ok()
        .and_then(|events| {
            events.into_iter().find(|event| event.get("state_key").and_then(Value::as_str) == Some("")).and_then(
                |event| {
                    event
                        .get("content")
                        .and_then(|content| content.get("guest_access"))
                        .and_then(Value::as_str)
                        .map(|value| value == "can_join")
                },
            )
        })
        .unwrap_or_else(|| summary.as_ref().is_some_and(|value| value.guest_access == "can_join"));

    Ok(Json(json!({
        "room_id": room_id,
        "name": room.name,
        "avatar_url": room.avatar_url,
        "topic": room.topic,
        "canonical_alias": room.canonical_alias,
        "joined_members_count": room.member_count,
        "invited_members_count": invited_members_count,
        "world_readable": room.is_public,
        "guest_can_join": guest_can_join,
        "membership": membership
    })))
}

/// See [`get_joined_rooms`].
pub(crate) async fn get_joined_rooms(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let room_ids = ctx.room_service.membership().get_joined_rooms(&auth_user.user_id).await?;

    Ok(Json(json!({
        "joined_rooms": room_ids
    })))
}

/// See [`get_my_rooms`].
pub(crate) async fn get_my_rooms(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let room_list = ctx.room_service.state().get_user_room_list(&auth_user.user_id).await?;

    Ok(Json(json!({
        "rooms": room_list,
        "total": room_list.len()
    })))
}

/// See [`get_user_rooms`].
pub(crate) async fn get_user_rooms(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let user_id = user_id.as_str();
    if user_id != auth_user.user_id {
        return Err(ApiError::forbidden("Access denied".to_string()));
    }

    let rooms = ctx.room_service.membership().get_joined_rooms(user_id).await?;

    Ok(Json(json!({
        "joined_rooms": rooms
    })))
}

/// MSC2666: Get rooms in common (mutual rooms) with another user.
///
/// Per the spec, `user_id` is a query parameter containing the MXID of the
/// target user whose mutual rooms are being queried against the authenticated
/// user from the access token.
/// Querying mutual rooms with yourself returns M_FORBIDDEN.
///
/// Response:
/// ```json
/// {
///   "joined": ["!room1:server", ...],
///   "next_batch_token": "optional_pagination_token"
/// }
/// ```
// reason: `get_mutual_rooms` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
#[allow(clippy::too_many_arguments)]
pub(crate) async fn get_mutual_rooms(
    State(ctx): State<RoomContext>,
    auth_user: AuthenticatedUser,
    crate::routes::extractors::MatrixQuery(query): crate::routes::extractors::MatrixQuery<MutualRoomsQuery>,
) -> Result<Json<Value>, ApiError> {
    let other_user_id =
        query.user_id.as_deref().ok_or_else(|| ApiError::bad_request("Missing user_id query parameter".to_string()))?;

    validate_user_id(other_user_id)?;

    let user_id = &auth_user.user_id;
    let other = other_user_id;

    // Prevent self-query per spec
    if user_id == other {
        return Err(ApiError::forbidden("You cannot query mutual rooms with yourself".to_string()));
    }

    // Limit handling with default.
    //
    // P4-fix: clamp BOTH ends. This previously used `.min(1000)` only, so a
    // client-supplied `?limit=-1` reached PostgreSQL as a negative LIMIT, which
    // errors ("LIMIT must not be negative"). That error was mapped to
    // ApiError::database_with_context ⇒ HTTP 500 — i.e. malformed client input
    // produced a server error instead of a sane clamped page. `limit=0` was
    // equally wrong in the other direction: the query fetches `limit + 1`
    // rows and reports has_more, so 0 returned an empty page *with* a
    // next_batch_token, inviting an infinite client pagination loop.
    // `metadata.rs` already uses `.clamp(1, 100)` for the same reason.
    let limit: i64 = synapse_common::pagination::clamp_page_limit(
        query.limit.as_deref().and_then(|v| v.parse::<i64>().ok()),
        100,
        1000,
    );

    // Pagination: supports both `from` and `batch_token` query param names
    let after = query.from.as_deref().or(query.batch_token.as_deref());

    let result = ctx.room_service.membership().get_mutual_rooms_between(user_id, other, limit, after).await?;

    Ok(Json(result))
}
