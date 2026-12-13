//! 房间别名端点：`GET/PUT/DELETE /directory/room/{room_id}/alias[/{room_alias}]`。
//!
//! 从 `directory_reporting.rs` 拆出，让主文件守住 600 行棘轮；语义不变。

use crate::routes::context::AdminContext;
use crate::routes::extractors::{AuthenticatedUser, MatrixPath, RoomAlias, RoomId};
use crate::routes::{ensure_room_member_admin, validate_room_alias, validate_room_id};
use crate::utils::auth::resolve_request_id;
use axum::{
    extract::{Json, State},
    http::HeaderMap,
};
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;

use super::ensure_room_alias_write_allowed;

/// See [`get_room_aliases`].
pub(crate) async fn get_room_aliases(
    State(ctx): State<AdminContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(room_id): MatrixPath<RoomId>,
) -> Result<Json<Value>, ApiError> {
    validate_room_id(&room_id)?;

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_member_admin(&ctx, &auth_user, &room_id, "You must be a room member to view aliases").await?;

    let aliases = ctx.room_service.state().get_room_aliases(&room_id).await?;
    Ok(Json(json!({ "aliases": aliases })))
}

/// See [`set_room_alias`].
pub(crate) async fn set_room_alias(
    State(ctx): State<AdminContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, room_alias)): MatrixPath<(RoomId, RoomAlias)>,
) -> Result<Json<Value>, ApiError> {
    let request_id = resolve_request_id(&headers);
    validate_room_alias(&room_alias)?;

    if room_alias.len() > 255 {
        return Err(ApiError::bad_request("Alias too long (max 255 characters)".to_string()));
    }

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    ensure_room_alias_write_allowed(&ctx, &auth_user, &room_id).await?;

    ctx.room_service.state().set_room_alias(&room_id, &room_alias, &auth_user.user_id).await?;
    ::tracing::info!(
        request_id = %request_id,
        room_id = %room_id,
        room_alias = %room_alias,
        user_id = %auth_user.user_id,
        "Set room alias"
    );
    Ok(Json(json!({
        "room_id": room_id,
        "alias": room_alias,
        "created_ts": current_timestamp_millis()
    })))
}

/// See [`delete_room_alias`].
///
/// 只删路径里点名的那个别名。`room_aliases` 以别名为主键、同一房间允许多个别名，
/// 因此**不能**按 `room_id` 批量删除（会连带删掉同房间的其它别名）。
pub(crate) async fn delete_room_alias(
    State(ctx): State<AdminContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixPath((room_id, room_alias)): MatrixPath<(RoomId, RoomAlias)>,
) -> Result<Json<Value>, ApiError> {
    let request_id = resolve_request_id(&headers);
    validate_room_id(&room_id)?;
    validate_room_alias(&room_alias)?;

    if !ctx.room_service.state().room_exists(&room_id).await? {
        return Err(ApiError::not_found("Room not found".to_string()));
    }

    // 别名不存在、或已指向别的房间：一律 404。按路径里的 room_id + alias 双重定位，
    // 避免「用 A 房间的权限删掉 B 房间的别名」以及「删一个连带删全部」。
    let alias_room = ctx.room_service.state().get_room_by_alias(&room_alias).await?;
    if alias_room.as_deref() != Some(&*room_id) {
        return Err(ApiError::not_found("Room alias not found".to_string()));
    }

    ensure_room_alias_write_allowed(&ctx, &auth_user, &room_id).await?;

    ctx.room_service.state().remove_room_alias_by_name(&room_alias).await?;
    ::tracing::info!(
        request_id = %request_id,
        room_id = %room_id,
        room_alias = %room_alias,
        user_id = %auth_user.user_id,
        "Deleted room alias"
    );
    Ok(Json(json!({})))
}
