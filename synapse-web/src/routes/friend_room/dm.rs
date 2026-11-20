use super::*;

pub(super) async fn get_friend_dm(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;
    let room_id: Option<String> = ctx.friend_room_service.get_existing_dm_room_id(&auth_user.user_id, &user_id).await?;

    // 联调报告 L-1：`room_id: null` 与「字段缺失」在 JSON 里不可区分，补
    // 显式 `exists` 字段；`room_id` 保留以兼容已联调客户端。
    let exists = room_id.is_some();
    Ok(Json(json!({
        "room_id": room_id,
        "exists": exists,
        "user_id": user_id,
    })))
}

pub(super) async fn create_friend_dm(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(user_id): MatrixPath<UserId>,
    body: Option<MatrixJson<CreateFriendDmRequest>>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;

    let is_private = body.and_then(|MatrixJson(payload)| payload.is_private).unwrap_or(false);
    let config = build_friend_dm_room_config(&user_id, is_private);

    let result: synapse_services::friend_room_service::EnsureDirectRoomResult = ctx
        .friend_room_service
        .ensure_direct_room(&auth_user.user_id, &user_id, config, Some(&auth_user.user_id))
        .await?;

    // P1-2.3：私密 DM 的默认 retention 只写在新建房间上；失败不阻断建房间本身
    // （房间已存在，重试会走 created=false 分支而不再补写，报 500 只会让客户端困惑）。
    if result.created && is_private {
        if let Err(error) = ctx.friend_room_service.apply_private_dm_default_retention(&result.room_id).await {
            ::tracing::warn!(
                room_id = %result.room_id,
                user_id = %auth_user.user_id,
                error = %error,
                "Failed to apply default retention for private DM"
            );
        }
    }

    Ok(Json(json!({
        "room_id": result.room_id,
        "user_id": user_id,
        "created": result.created,
        "is_private": is_private,
    })))
}
