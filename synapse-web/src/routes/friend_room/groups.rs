use super::*;

pub(super) async fn get_friend_suggestions(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixQuery(query): MatrixQuery<FriendSuggestionsQuery>,
) -> Result<Json<Value>, ApiError> {
    let suggestions: Vec<serde_json::Value> =
        ctx.friend_room_service.get_friend_suggestions(&auth_user.user_id, query.limit).await?;

    Ok(Json(json!({
        "suggestions": suggestions
    })))
}

// 好友分组相关处理函数

pub(super) async fn get_friend_groups(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let groups: Vec<serde_json::Value> = ctx.friend_room_service.get_friend_groups(&auth_user.user_id).await?;

    Ok(Json(json!({
        "groups": groups
    })))
}

pub(super) async fn create_friend_group(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<CreateGroupRequest>,
) -> Result<Json<Value>, ApiError> {
    if body.name.is_empty() || body.name.len() > 50 {
        return Err(ApiError::invalid_param("Group name must be between 1 and 50 characters".to_string()));
    }

    let group: serde_json::Value = ctx.friend_room_service.create_friend_group(&auth_user.user_id, &body.name).await?;

    Ok(Json(group))
}

pub(super) async fn delete_friend_group(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(group_id): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    ctx.friend_room_service.delete_friend_group(&auth_user.user_id, &group_id).await?;

    Ok(Json(json!({
        "deleted": true,
        "group_id": group_id,
        "deleted_ts": current_timestamp_millis()
    })))
}

pub(super) async fn rename_friend_group(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(group_id): MatrixPath<String>,
    MatrixJson(body): MatrixJson<RenameGroupRequest>,
) -> Result<Json<Value>, ApiError> {
    if body.name.is_empty() || body.name.len() > 50 {
        return Err(ApiError::invalid_param("Group name must be between 1 and 50 characters".to_string()));
    }

    ctx.friend_room_service.rename_friend_group(&auth_user.user_id, &group_id, &body.name).await?;

    Ok(Json(json!({
        "group_id": group_id,
        "name": body.name,
        "updated_ts": current_timestamp_millis()
    })))
}

pub(super) async fn add_friend_to_group(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((group_id, user_id)): MatrixPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;

    ctx.friend_room_service.add_friend_to_group(&auth_user.user_id, &group_id, &user_id).await?;

    Ok(Json(json!({
        "group_id": group_id,
        "user_id": user_id,
        "added_ts": current_timestamp_millis()
    })))
}

pub(super) async fn remove_friend_from_group(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath((group_id, user_id)): MatrixPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;

    ctx.friend_room_service.remove_friend_from_group(&auth_user.user_id, &group_id, &user_id).await?;

    Ok(Json(json!({
        "group_id": group_id,
        "user_id": user_id,
        "removed_ts": current_timestamp_millis()
    })))
}

pub(super) async fn get_friends_in_group(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(group_id): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    let friends: Vec<serde_json::Value> =
        ctx.friend_room_service.get_friends_in_group(&auth_user.user_id, &group_id).await?;

    Ok(Json(json!({
        "friends": friends
    })))
}

pub(super) async fn get_groups_for_user(
    State(ctx): State<FriendContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;

    let groups: Vec<serde_json::Value> =
        ctx.friend_room_service.get_groups_for_user(&auth_user.user_id, &user_id).await?;

    Ok(Json(json!({
        "groups": groups
    })))
}
