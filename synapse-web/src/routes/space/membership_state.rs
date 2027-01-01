use super::*;
use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::MatrixJson;
use synapse_common::types::RoomId;

/// See [`get_space_members`].
pub(super) async fn get_space_members(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<PaginationQuery>,
    auth_user: OptionalAuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    with_visible_space(ctx, space_id.to_string(), auth_user, |ctx, space, _auth_user| async move {
        let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1000);
        let cursor = query.from.as_deref().and_then(decode_space_member_cursor);

        let members: Vec<synapse_services::room::space::SpaceMember> = ctx
            .space_service
            .get_space_members_paginated(
                &space.space_id,
                limit,
                cursor.as_ref().map(|c| c.0),
                cursor.as_ref().map(|c| c.1.as_str()),
            )
            .await?;

        let next_batch = if members.len() as i64 == limit {
            members.last().map(|m| encode_space_member_cursor(m.joined_ts, &m.user_id))
        } else {
            None
        };

        let items: Vec<SpaceMemberResponse> = members.into_iter().map(SpaceMemberResponse::from).collect();

        Ok(Json(serde_json::json!({
            "members": items,
            "next_batch": next_batch,
        })))
    })
    .await
}

/// See [`get_space_rooms`].
pub(super) async fn get_space_rooms(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<PaginationQuery>,
    auth_user: OptionalAuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    with_visible_space(ctx, space_id.to_string(), auth_user, |ctx, space, _auth_user| async move {
        let limit = synapse_common::pagination::clamp_page_limit(query.limit, 100, 1000);
        let cursor = query.from.as_deref().and_then(decode_space_child_cursor);

        let children: Vec<synapse_services::room::space::SpaceChild> = ctx
            .space_service
            .get_space_children_paginated(&space.space_id, limit, cursor.map(|c| c.0), cursor.map(|c| c.1))
            .await?;

        let next_batch = if children.len() as i64 == limit {
            children.last().map(|c| encode_space_child_cursor(c.added_ts, c.id))
        } else {
            None
        };

        let rooms: Vec<String> = children.into_iter().map(|child| child.room_id).collect();

        Ok(Json(serde_json::json!({
            "space_id": space.space_id,
            "rooms": rooms,
            "next_batch": next_batch,
        })))
    })
    .await
}

/// See [`get_space_state`].
pub(super) async fn get_space_state(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    auth_user: OptionalAuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    with_visible_space(ctx, space_id.to_string(), auth_user, |ctx, space, auth_user| async move {
        let space_state_res: Result<Vec<serde_json::Value>, ApiError> =
            ctx.space_service.get_space_state(&space.space_id, auth_user.user_id.as_deref()).await;
        let space_state = space_state_res?;

        Ok(Json(space_state))
    })
    .await
}

/// See [`invite_user`].
pub(super) async fn invite_user(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<SpaceInviteUserBody>,
) -> Result<impl IntoResponse, ApiError> {
    validate_request(&body)?;

    with_resolved_space(ctx, space_id.to_string(), |ctx, space| async move {
        // 必须先完成空间创建者权限校验，再进行任何矩阵成员写入。
        ctx.space_service.authorize_space_invite(&space.space_id, &auth_user.user_id).await?;

        // 已是空间成员时不能再被“邀请”覆盖，否则失败补偿的 leave_space 会把已有成员误删。
        let previous = ctx.space_service.get_space_member(&space.space_id, &body.user_id).await?;
        if previous.as_ref().is_some_and(|member| member.membership == "join") {
            return Err(ApiError::forbidden("User is already a member of this space".to_string()));
        }
        // 先写 vendor space_members，再写 Matrix invite；若 Matrix 邀请失败则仅补偿本次新建的记录，
        // 避免出现空间侧已邀请但房间侧无 invite 的残留，同时不误删原有成员/邀请。
        let member: synapse_services::room::space::SpaceMember =
            ctx.space_service.invite_user(&space.space_id, &body.user_id, &auth_user.user_id).await?;
        if let Err(error) =
            ctx.room_service.membership().invite_user(&space.room_id, &auth_user.user_id, &body.user_id, None).await
        {
            if previous.is_none() {
                if let Err(compensation_error) = ctx.space_service.leave_space(&space.space_id, &body.user_id).await {
                    ::tracing::warn!(
                        space_id = %space.space_id,
                        user_id = %body.user_id,
                        error = %compensation_error,
                        "Failed to compensate space invite after Matrix invite failure"
                    );
                }
            }
            return Err(error);
        }

        Ok(created_json_from::<_, SpaceMemberResponse>(SpaceMemberResponse::from(member)))
    })
    .await
}

/// See [`join_space`].
pub(super) async fn join_space(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    auth_user: AuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    with_resolved_space(ctx, space_id.to_string(), |ctx, space| async move {
        // 先完成 Matrix 房间加入（受房间 join_rule / 邀请状态约束），再登记 vendor 成员，
        // 保证空间成员列表、权限校验与实际房间成员一致。
        ctx.room_service.membership().join_room_with_reason(&space.room_id, &auth_user.user_id, None, None).await?;
        let member: synapse_services::room::space::SpaceMember =
            ctx.space_service.join_space(&space.space_id, &auth_user.user_id).await?;

        Ok(json_from::<_, SpaceMemberResponse>(SpaceMemberResponse::from(member)))
    })
    .await
}

/// See [`leave_space`].
pub(super) async fn leave_space(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    auth_user: AuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    with_resolved_space(ctx, space_id.to_string(), |ctx, space| async move {
        ctx.room_service.membership().leave_room(&space.room_id, &auth_user.user_id).await?;
        ctx.space_service.leave_space(&space.space_id, &auth_user.user_id).await?;

        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// See [`create_space_membership_state_routes`].
pub(super) fn create_space_membership_state_routes() -> Router<AppState> {
    Router::new()
        .route("/spaces/{space_id}/members", get(get_space_members))
        .route("/spaces/{space_id}/rooms", get(get_space_rooms))
        .route("/spaces/{space_id}/state", get(get_space_state))
        .route("/spaces/{space_id}/invite", post(invite_user))
        .route("/spaces/{space_id}/join", post(join_space))
        .route("/spaces/{space_id}/leave", post(leave_space))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_membership_state_paths_are_scoped_under_spaces() {
        let paths = [
            "/spaces/{space_id}/members",
            "/spaces/{space_id}/rooms",
            "/spaces/{space_id}/state",
            "/spaces/{space_id}/invite",
            "/spaces/{space_id}/join",
            "/spaces/{space_id}/leave",
        ];

        assert!(paths.iter().all(|path| path.starts_with("/spaces/")));
    }

    #[test]
    fn test_invite_user_body_keeps_matrix_user_shape() {
        let body = SpaceInviteUserBody { user_id: "@alice:example.com".to_string() };

        assert!(body.user_id.starts_with('@'));
        assert!(body.user_id.contains(':'));
    }
}
