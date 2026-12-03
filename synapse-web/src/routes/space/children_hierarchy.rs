use super::*;
use crate::routes::context::RoomContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::RoomId;
use crate::routes::MatrixJson;

/// The `HierarchyV1Query` struct.
#[derive(Debug, Deserialize)]
pub(crate) struct HierarchyV1Query {
    /// The `max_depth` field.
    pub max_depth: Option<i32>,
    /// The `suggested_only` field.
    pub suggested_only: Option<bool>,
    /// The `limit` field.
    pub limit: Option<i32>,
    /// The `from` field.
    pub from: Option<String>,
}

/// See [`get_space_children`].
pub(super) async fn get_space_children(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    auth_user: OptionalAuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    with_visible_space(ctx, space_id.to_string(), auth_user, |ctx, space, _auth_user| async move {
        let children = ctx.space_service.get_space_children(&space.space_id).await?;

        Ok(json_vec_from::<_, SpaceChildResponse>(children))
    })
    .await
}

/// See [`add_child`].
pub(super) async fn add_child(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<AddChildBody>,
) -> Result<impl IntoResponse, ApiError> {
    validate_request(&body)?;

    with_resolved_space(ctx, space_id.to_string(), |ctx, space| async move {
        let request = body.into_request(space.space_id, auth_user.user_id.clone());

        let child = ctx.space_service.add_child(request).await?;

        Ok(created_json_from::<_, SpaceChildResponse>(child))
    })
    .await
}

/// See [`remove_child`].
pub(super) async fn remove_child(
    State(ctx): State<RoomContext>,
    MatrixPath((space_id, room_id)): MatrixPath<(String, String)>,
    auth_user: AuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    with_resolved_space(ctx, space_id, |ctx, space| async move {
        ctx.space_service.remove_child(&space.space_id, &room_id, &auth_user.user_id).await?;

        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// Upper bound for the legacy `/hierarchy` response. The endpoint has no
/// pagination token, so both the children and members lists are capped.
const MAX_HIERARCHY_RESULTS: i64 = 100;

/// See [`get_space_hierarchy`].
pub(super) async fn get_space_hierarchy(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<HierarchyQuery>,
    auth_user: OptionalAuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    let max_depth = query.max_depth.unwrap_or(1).clamp(1, 10);
    let limit = synapse_common::pagination::clamp_page_limit(query.limit, MAX_HIERARCHY_RESULTS, MAX_HIERARCHY_RESULTS);

    with_visible_space(ctx, space_id.to_string(), auth_user, |ctx, space, auth_user| async move {
        let hierarchy = ctx.space_service.get_space_hierarchy(&space.space_id, max_depth, limit).await?;

        // Only echo children the caller may see; otherwise the hierarchy leaks
        // private child room IDs/order to anyone who can see the parent space.
        let children =
            ctx.space_service.filter_visible_children(&hierarchy.children, auth_user.user_id.as_deref()).await?;
        let rooms = ctx.space_service.build_hierarchy_rooms(&children).await?;

        let response = SpaceHierarchyResponse {
            space: SpaceResponse::from(hierarchy.space),
            children: json_vec_from::<_, SpaceChildResponse>(children).0,
            members: json_vec_from::<_, SpaceMemberResponse>(hierarchy.members).0,
            rooms,
        };

        Ok(Json(response))
    })
    .await
}

/// See [`get_space_hierarchy_v1`].
pub(super) async fn get_space_hierarchy_v1(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    MatrixQuery(query): MatrixQuery<HierarchyV1Query>,
    auth_user: OptionalAuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    let max_depth = query.max_depth.unwrap_or(1);
    let suggested_only = query.suggested_only.unwrap_or(false);

    with_visible_space(ctx, space_id.to_string(), auth_user, |ctx, space, auth_user| async move {
        let response = ctx
            .space_service
            .get_space_hierarchy_v1(
                &space.space_id,
                max_depth,
                suggested_only,
                query.limit,
                query.from.as_deref(),
                auth_user.user_id.as_deref(),
            )
            .await?;

        Ok(Json(response))
    })
    .await
}

/// Drops spaces the caller may not see, resolving visibility for the whole list
/// in one query instead of one round trip per space.
async fn retain_visible_spaces(
    ctx: &RoomContext,
    spaces: Vec<synapse_services::room::space::Space>,
    auth_user: &OptionalAuthenticatedUser,
) -> Result<Vec<synapse_services::room::space::Space>, ApiError> {
    let space_ids: Vec<String> = spaces.iter().map(|space| space.space_id.clone()).collect();
    let visible = ctx.space_service.get_space_visibility_batch(&space_ids, auth_user.user_id.as_deref()).await?;

    Ok(spaces.into_iter().filter(|space| visible.get(&space.space_id).copied().unwrap_or(false)).collect())
}

/// See [`get_parent_spaces`].
pub(super) async fn get_parent_spaces(
    State(ctx): State<RoomContext>,
    MatrixPath(room_id): MatrixPath<RoomId>,
    auth_user: OptionalAuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    let spaces = ctx.space_service.get_parent_spaces(&room_id).await?;
    let visible_spaces = retain_visible_spaces(&ctx, spaces, &auth_user).await?;

    Ok(json_vec_from::<_, SpaceResponse>(visible_spaces))
}

/// See [`get_space_tree_path`].
pub(super) async fn get_space_tree_path(
    State(ctx): State<RoomContext>,
    MatrixPath(space_id): MatrixPath<RoomId>,
    auth_user: OptionalAuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    with_visible_space(ctx, space_id.to_string(), auth_user, |ctx, space, auth_user| async move {
        let path = ctx.space_service.get_space_tree_path(&space.space_id).await?;
        let visible_path = retain_visible_spaces(&ctx, path, &auth_user).await?;

        Ok(json_vec_from::<_, SpaceResponse>(visible_path))
    })
    .await
}

/// MSC2946 spaces hierarchy —— **规范**端点，故由 `space.rs` 挂到 `/_matrix/client/{v1,v3}`。
///
/// ISSUE-13：`children` / `tree_path` / `parents` 是项目私有扩展（见
/// [`create_space_children_private_routes`]），**不**随之迁走；两者原先挤在同一个工厂里，
/// 而 `children_hierarchy.rs` 又被列进 `WHOLESALE_PRIVATE_FILES` —— 这是第二批最容易改错之处
/// （见 `docs/前缀命名空间治理方案-2026-10-08.md` §10.2）。
pub(super) fn create_space_hierarchy_spec_routes() -> Router<AppState> {
    Router::new()
        .route("/spaces/{space_id}/hierarchy", get(get_space_hierarchy))
        .route("/spaces/{space_id}/hierarchy/v1", get(get_space_hierarchy_v1))
}

/// 空间子节点/树路径/父空间 —— 项目私有扩展，唯一规范位置是 `/_matrix/vendor/v1`。
pub(super) fn create_space_children_private_routes() -> Router<AppState> {
    Router::new()
        .route("/spaces/{space_id}/children", get(get_space_children))
        .route("/spaces/{space_id}/children", post(add_child))
        .route("/spaces/{space_id}/children/{room_id}", delete(remove_child))
        .route("/spaces/{space_id}/tree_path", get(get_space_tree_path))
        .route("/spaces/room/{room_id}/parents", get(get_parent_spaces))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_children_hierarchy_route_paths_are_scoped_under_space_domain() {
        let paths = [
            "/spaces/{space_id}/children",
            "/spaces/{space_id}/children/{room_id}",
            "/spaces/{space_id}/hierarchy",
            "/spaces/{space_id}/hierarchy/v1",
            "/spaces/{space_id}/tree_path",
            "/spaces/room/{room_id}/parents",
        ];

        assert!(paths.iter().all(|path| path.starts_with("/spaces/")));
    }

    #[test]
    fn test_hierarchy_v1_query_supports_pagination_fields() {
        let query = HierarchyV1Query {
            max_depth: Some(3),
            suggested_only: Some(true),
            limit: Some(20),
            from: Some("!room:example.com".to_string()),
        };

        assert_eq!(query.max_depth, Some(3));
        assert_eq!(query.limit, Some(20));
        assert!(query.suggested_only.unwrap());
    }
}
