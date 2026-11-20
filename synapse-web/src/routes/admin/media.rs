use crate::routes::context::AdminContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::AdminUser;
use crate::routes::MatrixJson;
use axum::{
    extract::State,
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use synapse_common::types::{MediaId, RoomId, ServerName, UserId};
use synapse_common::ApiError;
use synapse_services::admin_media_service::decode_media_cursor;

/// Request body for room-level media quarantine/unquarantine.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct QuarantineRoomMediaRequest {
    /// Optional user_id to filter which media to act on.
    #[serde(default)]
    pub user_id: Option<String>,
}

/// Request body for `POST /_synapse/admin/v1/media/delete`.
///
/// Either or both of `before_ts` and `max_size` may be provided, but at least one of them
/// must be positive: leaving both unset (or `0`) is rejected with 400 as a caller mistake
/// (each dimension only gates its own comparison — see the storage doc).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteMediaByPolicyRequest {
    /// Delete local media whose `created_ts` is before this Unix
    /// timestamp in milliseconds. `0` or omitted means "no time filter".
    #[serde(default)]
    pub before_ts: Option<i64>,
    /// Delete local media whose `size` exceeds this many bytes.
    /// `0` or omitted means "no size filter".
    #[serde(default)]
    pub max_size: Option<i64>,
}

/// Query parameters accepted by [`get_all_media`] and [`get_room_media`].
///
/// Deliberately **not** `deny_unknown_fields`: the handlers used to take a bare
/// `HashMap<String, String>` and ignored unknown parameters.
#[derive(Debug, Default, Deserialize)]
pub struct MediaPageQuery {
    limit: Option<String>,
    from: Option<String>,
}

/// Query parameters accepted by [`get_media_quarantine_changes`].
///
/// B-27: upstream names the cursor `from`; `since` is kept as an alias for one
/// release so existing admin tooling does not silently fall back to page one.
/// 有意开放未知字段：旧 handler 是 `Query<HashMap>`，忽略未知参数（P2-C 裁决）。
#[derive(Debug, Default, Deserialize)]
pub struct MediaQuarantineChangesQuery {
    #[serde(alias = "since")]
    from: Option<String>,
    limit: Option<String>,
}

/// Query parameters accepted by [`get_global_media_quarantine_changes`].
/// 有意开放未知字段：旧 handler 是 `Query<HashMap>`，忽略未知参数（P2-C 裁决）。
#[derive(Debug, Default, Deserialize)]
pub struct GlobalMediaQuarantineChangesQuery {
    from: Option<String>,
}

/// Query parameters accepted by [`purge_media_cache`].
/// 有意开放未知字段：旧 handler 是 `Query<HashMap>`，忽略未知参数（P2-C 裁决）。
#[derive(Debug, Default, Deserialize)]
pub struct PurgeMediaCacheQuery {
    before_ts: Option<String>,
}

/// See [`create_media_router`].
pub fn create_media_router() -> Router<crate::routes::AppState> {
    Router::new()
        .route("/_synapse/admin/v1/media", get(get_all_media))
        .route("/_synapse/admin/v1/media/{media_id}", get(get_media_info))
        .route("/_synapse/admin/v1/media/{media_id}", delete(delete_media))
        .route("/_synapse/admin/v1/media/quota", get(get_media_quota))
        // Upstream-shaped two-segment aliases for media detail/delete.
        .route("/_synapse/admin/v1/media/{server_name}/{media_id}", get(get_media_info_by_server))
        .route("/_synapse/admin/v1/media/{server_name}/{media_id}", delete(delete_media_by_server))
        .route("/_synapse/admin/v1/users/{user_id}/media", get(get_user_media))
        .route("/_synapse/admin/v1/users/{user_id}/media", delete(delete_user_media))
        .route("/_synapse/admin/v1/rooms/{room_id}/media", get(get_room_media))
        .route("/_synapse/admin/v1/rooms/{room_id}/media/{media_id}", delete(delete_room_media))
        .route("/_synapse/admin/v1/quarantine_media/{media_id}/changes", get(get_media_quarantine_changes))
        .route("/_synapse/admin/v1/media/quarantine_changes", get(get_global_media_quarantine_changes))
        .route("/_synapse/admin/v1/media/quarantine/{server_name}/{media_id}", post(quarantine_media))
        .route("/_synapse/admin/v1/media/unquarantine/{server_name}/{media_id}", post(unquarantine_media))
        .route("/_synapse/admin/v1/rooms/{room_id}/media/quarantine", post(quarantine_room_media))
        .route("/_synapse/admin/v1/rooms/{room_id}/media/unquarantine", post(unquarantine_room_media))
        .route("/_synapse/admin/v1/media/protect/{server_name}/{media_id}", post(protect_media))
        // Upstream shape carries no `{server_name}` segment for protect-by-id.
        .route("/_synapse/admin/v1/media/protect/{media_id}", post(protect_media_by_id))
        // ─────────────────────────────────────────────────────────────────────
        // U-5: Missing endpoints being implemented
        // ─────────────────────────────────────────────────────────────────────
        .route("/_synapse/admin/v1/user/{user_id}/media/quarantine", post(quarantine_user_media))
        .route("/_synapse/admin/v1/media/delete", post(delete_media_by_policy))
        .route("/_synapse/admin/v1/purge_media_cache", post(purge_media_cache))
        .route("/_synapse/admin/v1/media/unprotect/{media_id}", post(unprotect_media_by_id))
}

/// See [`get_all_media`].
#[axum::debug_handler]
pub async fn get_all_media(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    crate::routes::extractors::MatrixQuery(params): crate::routes::extractors::MatrixQuery<MediaPageQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = params.limit.as_deref().and_then(|v| v.parse().ok()).unwrap_or(100_i64).clamp(1, 500);
    let cursor = decode_media_cursor(params.from.as_deref());

    let page = ctx.admin_media_service.get_all_media(limit, cursor).await?;

    let media_list: Vec<Value> = page
        .media
        .iter()
        .map(|row| {
            // 前端要靠 media_id 构造 `mxc://<server>/<id>` 才能渲染缩略图/预览；
            // 只给裸 media_id 不够（拿不到 server），所以这里补 server_name，
            // 并直接给出拼好的 content_uri（与 `GET /media/{server}/{id}` 的返回保持一致）。
            let content_uri = format!("mxc://{}/{}", row.server_name, row.media_id);
            json!({
                "media_id": row.media_id,
                "media_type": row.content_type,
                "upload_name": row.file_name,
                "created_ts": row.created_ts,
                "last_access_ts": row.last_accessed_at,
                "media_length": row.size,
                "user_id": row.uploader_user_id,
                "quarantined": row.quarantined,
                "server_name": row.server_name,
                "content_uri": content_uri
            })
        })
        .collect();

    Ok(Json(json!({
        "media": media_list,
        "total": media_list.len(),
        "next_batch": page.next_batch
    })))
}

/// See [`get_media_info`].
#[axum::debug_handler]
pub async fn get_media_info(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(media_id): MatrixPath<MediaId>,
) -> Result<Json<Value>, ApiError> {
    let media = ctx.admin_media_service.get_media_info(&media_id).await?;

    match media {
        Some(row) => Ok(Json(json!({
            "media_id": row.media_id,
            "media_type": row.content_type,
            "upload_name": row.file_name,
            "created_ts": row.created_ts,
            "last_access_ts": row.last_accessed_at,
            "media_length": row.size,
            "user_id": row.uploader_user_id,
            "quarantined": row.quarantined
        }))),
        None => Err(ApiError::not_found("Media not found".to_string())),
    }
}

/// See [`delete_media`].
#[axum::debug_handler]
pub async fn delete_media(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(media_id): MatrixPath<MediaId>,
) -> Result<Json<Value>, ApiError> {
    ctx.admin_media_service.delete_media(&media_id).await?;

    Ok(Json(json!({})))
}

/// Upstream-shaped two-segment alias of [`get_media_info`].
///
/// Backs `GET /_synapse/admin/v1/media/{server_name}/{media_id}`. The
/// `{server_name}` segment is accepted for compatibility; this implementation
/// resolves local media by `media_id` only.
#[axum::debug_handler]
pub async fn get_media_info_by_server(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath((_server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
) -> Result<Json<Value>, ApiError> {
    get_media_info(admin, State(ctx), MatrixPath(media_id)).await
}

/// Upstream-shaped two-segment alias of [`delete_media`].
///
/// Backs `DELETE /_synapse/admin/v1/media/{server_name}/{media_id}`. The
/// `{server_name}` segment is accepted for compatibility; this implementation
/// deletes local media by `media_id` only.
#[axum::debug_handler]
pub async fn delete_media_by_server(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath((_server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
) -> Result<Json<Value>, ApiError> {
    delete_media(admin, State(ctx), MatrixPath(media_id)).await
}

/// See [`get_media_quota`].
#[axum::debug_handler]
pub async fn get_media_quota(_admin: AdminUser, State(ctx): State<AdminContext>) -> Result<Json<Value>, ApiError> {
    let quota = ctx.admin_media_service.get_media_quota().await?;

    Ok(Json(json!({
        "total_size": quota.total_size,
        "total_count": quota.total_count,
        "default_size_limit": 10000000000i64,
        "default_count_limit": 100
    })))
}

/// See [`get_user_media`].
#[axum::debug_handler]
pub async fn get_user_media(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
    MatrixQuery(params): MatrixQuery<MediaPageQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = params.limit.as_deref().and_then(|v| v.parse().ok()).unwrap_or(100_i64).clamp(1, 500);
    let cursor = decode_media_cursor(params.from.as_deref());

    let (_canonical_user_id, page) = ctx.admin_media_service.get_user_media(&user_id, limit, cursor).await?;

    let media_list: Vec<Value> = page
        .media
        .iter()
        .map(|row| {
            json!({
                "media_id": row.media_id,
                "media_type": row.content_type,
                "upload_name": row.file_name,
                "created_ts": row.created_ts,
                "media_length": row.size
            })
        })
        .collect();

    Ok(Json(json!({ "media": media_list, "total": media_list.len(), "next_batch": page.next_batch })))
}

/// See [`delete_user_media`].
#[axum::debug_handler]
pub async fn delete_user_media(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let deleted = ctx.admin_media_service.delete_user_media(&user_id).await?;

    Ok(Json(json!({ "deleted": deleted })))
}

/// See [`get_media_quarantine_changes`].
#[axum::debug_handler]
pub async fn get_media_quarantine_changes(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(media_id): MatrixPath<MediaId>,
    crate::routes::extractors::MatrixQuery(params): crate::routes::extractors::MatrixQuery<MediaQuarantineChangesQuery>,
) -> Result<Json<Value>, ApiError> {
    let since = params.from.as_deref().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0).max(0);
    let limit = params.limit.as_deref().and_then(|v| v.parse().ok()).unwrap_or(100_i64).clamp(1, 500);

    let changes = ctx.admin_media_service.get_media_quarantine_changes(&media_id, since, limit).await?;

    let changes_json: Vec<Value> = changes
        .iter()
        .map(|c| {
            json!({
                "stream_id": c.stream_id,
                "media_id": c.media_id,
                "server_name": c.server_name,
                "change_type": c.change_type,
                "changed_by": c.changed_by,
                "created_ts": c.created_ts
            })
        })
        .collect();

    Ok(Json(json!({ "changes": changes_json, "total": changes_json.len() })))
}

/// List quarantine changes across all media (global stream).
///
/// Backs `GET /_synapse/admin/v1/media/quarantine_changes`. Follows upstream
/// pagination: the `from` query parameter is the last-seen `stream_id`
/// (default `0`) and the page size is fixed at 100. Returns
/// `{next_batch, changes: [{origin, media_id, quarantined}]}`.
#[axum::debug_handler]
pub async fn get_global_media_quarantine_changes(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    crate::routes::extractors::MatrixQuery(params): crate::routes::extractors::MatrixQuery<
        GlobalMediaQuarantineChangesQuery,
    >,
) -> Result<Json<Value>, ApiError> {
    let from_id = params.from.as_deref().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0).max(0);
    let limit = 100_i64;

    let changes = ctx.admin_media_service.get_global_media_quarantine_changes(from_id, limit).await?;

    let next_batch = changes.last().map_or(from_id, |c| c.stream_id);

    let changes_json: Vec<Value> = changes
        .iter()
        .map(|c| {
            let origin = if c.server_name.is_empty() { ctx.server_name.clone() } else { c.server_name.clone() };
            json!({
                "origin": origin,
                "media_id": c.media_id,
                "quarantined": c.change_type == "quarantine"
            })
        })
        .collect();

    Ok(Json(json!({ "next_batch": next_batch, "changes": changes_json })))
}

/// See [`quarantine_media`].
///
/// Backs `POST /_synapse/admin/v1/media/quarantine/{server_name}/{media_id}`.
#[axum::debug_handler]
pub async fn quarantine_media(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
) -> Result<Json<Value>, ApiError> {
    let stream_id = ctx.admin_media_service.quarantine_media(&server_name, &media_id, &admin.user_id).await?;

    Ok(Json(json!({
        "stream_id": stream_id,
        "media_id": media_id,
        "server_name": server_name,
        "quarantined": true,
        "changed_by": admin.user_id
    })))
}

/// See [`unquarantine_media`].
///
/// Backs `POST /_synapse/admin/v1/media/unquarantine/{server_name}/{media_id}`.
#[axum::debug_handler]
pub async fn unquarantine_media(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
) -> Result<Json<Value>, ApiError> {
    let stream_id = ctx.admin_media_service.unquarantine_media(&server_name, &media_id, &admin.user_id).await?;

    Ok(Json(json!({
        "stream_id": stream_id,
        "media_id": media_id,
        "server_name": server_name,
        "quarantined": false,
        "changed_by": admin.user_id
    })))
}

/// See [`get_room_media`].
///
/// Backs `GET /_synapse/admin/v1/rooms/{room_id}/media`.
/// Lists all media in a room (local and remote).
#[axum::debug_handler]
pub async fn get_room_media(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(room_id): MatrixPath<RoomId>,
    crate::routes::extractors::MatrixQuery(params): crate::routes::extractors::MatrixQuery<MediaPageQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = params.limit.as_deref().and_then(|v| v.parse().ok()).unwrap_or(100_i64).clamp(1, 500);
    let cursor = decode_media_cursor(params.from.as_deref());

    let page = ctx.admin_media_service.get_room_media(&room_id, limit, cursor).await?;

    let media_list: Vec<Value> = page
        .media
        .iter()
        .map(|row| {
            json!({
                "media_id": row.media_id,
                "media_type": row.content_type,
                "upload_name": row.file_name,
                "created_ts": row.created_ts,
                "media_length": row.size
            })
        })
        .collect();

    Ok(Json(json!({
        "media": media_list,
        "total": media_list.len(),
        "next_batch": page.next_batch
    })))
}

/// See [`delete_room_media`].
///
/// Backs `DELETE /_synapse/admin/v1/rooms/{room_id}/media/{media_id}`.
/// Deletes a specific media item from a room.
#[axum::debug_handler]
pub async fn delete_room_media(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath((room_id, media_id)): MatrixPath<(RoomId, MediaId)>,
) -> Result<Json<Value>, ApiError> {
    ctx.admin_media_service.delete_room_media(&room_id, &media_id).await?;

    Ok(Json(json!({})))
}

/// Quarantine media in a room, optionally filtered by user.
///
/// Backs `POST /_synapse/admin/v1/rooms/{roomId}/media/quarantine`.
/// The request body may contain a `user_id` to limit quarantine to that user's media.
#[axum::debug_handler]
pub async fn quarantine_room_media(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixJson(body): MatrixJson<QuarantineRoomMediaRequest>,
) -> Result<Json<Value>, ApiError> {
    let stream_id =
        ctx.admin_media_service.quarantine_room_media(&room_id, body.user_id.as_deref(), &admin.user_id).await?;

    Ok(Json(json!({
        "stream_id": stream_id,
        "room_id": room_id,
        "quarantined": true,
        "changed_by": admin.user_id
    })))
}

/// Unquarantine media in a room, optionally filtered by user.
///
/// Backs `POST /_synapse/admin/v1/rooms/{roomId}/media/unquarantine`.
/// The request body may contain a `user_id` to limit unquarantine to that user's media.
#[axum::debug_handler]
pub async fn unquarantine_room_media(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(room_id): MatrixPath<RoomId>,
    MatrixJson(body): MatrixJson<QuarantineRoomMediaRequest>,
) -> Result<Json<Value>, ApiError> {
    let stream_id =
        ctx.admin_media_service.unquarantine_room_media(&room_id, body.user_id.as_deref(), &admin.user_id).await?;

    Ok(Json(json!({
        "stream_id": stream_id,
        "room_id": room_id,
        "quarantined": false,
        "changed_by": admin.user_id
    })))
}

/// Protect media from automatic quarantine.
///
/// Backs `POST /_synapse/admin/v1/media/protect/{serverName}/{mediaId}`.
#[axum::debug_handler]
pub async fn protect_media(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath((server_name, media_id)): MatrixPath<(ServerName, MediaId)>,
) -> Result<Json<Value>, ApiError> {
    let stream_id = ctx.admin_media_service.protect_media(&server_name, &media_id, &admin.user_id).await?;

    Ok(Json(json!({
        "stream_id": stream_id,
        "server_name": server_name,
        "media_id": media_id,
        "protected": true,
        "changed_by": admin.user_id
    })))
}

/// Protect media by `media_id` alone.
///
/// Backs the upstream `POST /_synapse/admin/v1/media/protect/{media_id}` shape
/// (no `{server_name}` segment). The local server name is used as the
/// `server_name` for the underlying protect operation.
#[axum::debug_handler]
pub async fn protect_media_by_id(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(media_id): MatrixPath<MediaId>,
) -> Result<Json<Value>, ApiError> {
    let stream_id = ctx.admin_media_service.protect_media(&ctx.server_name, &media_id, &admin.user_id).await?;

    Ok(Json(json!({
        "stream_id": stream_id,
        "server_name": ctx.server_name,
        "media_id": media_id,
        "protected": true,
        "changed_by": admin.user_id
    })))
}

// ─────────────────────────────────────────────────────────────────────────────
// U-5: Missing endpoint handlers
// ─────────────────────────────────────────────────────────────────────────────

/// Quarantine all media uploaded by a given user.
///
/// Backs `POST /_synapse/admin/v1/user/{user_id}/media/quarantine`.
#[axum::debug_handler]
pub async fn quarantine_user_media(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let stream_id = ctx.admin_media_service.quarantine_user_media(&user_id, &admin.user_id).await?;

    Ok(Json(json!({
        "stream_id": stream_id,
        "user_id": user_id,
        "quarantined": true,
        "changed_by": admin.user_id
    })))
}

/// Batch-delete local media by policy.
///
/// Backs `POST /_synapse/admin/v1/media/delete`.
/// Parameters are optional and `0` means "no limit on that dimension"; the service rejects
/// the request with 400 when neither dimension is set (see [`DeleteMediaByPolicyRequest`]).
#[axum::debug_handler]
pub async fn delete_media_by_policy(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixJson(body): MatrixJson<DeleteMediaByPolicyRequest>,
) -> Result<Json<Value>, ApiError> {
    let before_ts = body.before_ts.unwrap_or(0);
    let max_size = body.max_size.unwrap_or(0);

    let deleted = ctx.admin_media_service.delete_media_by_policy(before_ts, max_size).await?;

    Ok(Json(json!({
        "deleted": deleted
    })))
}

/// Unprotect a media item so it can be quarantined or deleted again.
///
/// Backs `POST /_synapse/admin/v1/media/unprotect/{media_id}`.
#[axum::debug_handler]
pub async fn unprotect_media_by_id(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(media_id): MatrixPath<MediaId>,
) -> Result<Json<Value>, ApiError> {
    let stream_id = ctx.admin_media_service.unprotect_media(&media_id, &admin.user_id).await?;

    Ok(Json(json!({
        "stream_id": stream_id,
        "media_id": media_id,
        "unprotected": true,
        "changed_by": admin.user_id
    })))
}

/// Purge remote media from the local cache.
///
/// Backs `POST /_synapse/admin/v1/purge_media_cache?before_ts=<unix_ms>`.
/// In this implementation only local media exists, so this degrades to deleting
/// local media that matches the access-time policy.
///
/// `before_ts` is mandatory in practice: the service rejects a missing, unparseable or
/// non-positive value with 400, because the storage predicate also matches rows that were
/// never accessed (`last_accessed_at IS NULL`) and `before_ts = 0` would purge all of them.
#[axum::debug_handler]
pub async fn purge_media_cache(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    crate::routes::extractors::MatrixQuery(params): crate::routes::extractors::MatrixQuery<PurgeMediaCacheQuery>,
) -> Result<Json<Value>, ApiError> {
    let before_ts = params.before_ts.as_deref().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);

    let purged = ctx.admin_media_service.purge_media_cache(before_ts).await?;

    Ok(Json(json!({ "deleted": purged })))
}
