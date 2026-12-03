use crate::routes::context::AdminContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::MatrixQuery;
use crate::routes::extractors::ServerName;
use crate::routes::AdminUser;
use crate::routes::MatrixJson;
use axum::{
    extract::State,
    routing::{delete, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::ApiError;
use synapse_common::{MAX_PAGINATION_LIMIT, MIN_PAGINATION_LIMIT};
use synapse_services::admin_federation_service::{
    decode_destination_cursor, decode_pending_federation_cursor, encode_destination_cursor,
    encode_pending_federation_cursor,
};
use synapse_services::federation_blacklist_service::decode_federation_blacklist_cursor;
use tracing::info;

/// See [`create_federation_router`].
pub fn create_federation_router() -> Router<crate::routes::AppState> {
    Router::new()
        .route("/_synapse/admin/v1/federation/destinations", get(get_destinations))
        .route("/_synapse/admin/v1/federation/destinations/{destination}", get(get_destination))
        .route("/_synapse/admin/v1/federation/destinations/{destination}/reset_connection", post(reset_connection))
        .route("/_synapse/admin/v1/federation/destinations/{destination}", delete(delete_destination))
        .route("/_synapse/admin/v1/federation/destinations/{destination}/rooms", get(get_destination_rooms))
        .route("/_synapse/admin/v1/federation/rewrite", post(rewrite_federation))
        .route("/_synapse/admin/v1/federation/resolve", post(resolve_federation))
        .route("/_synapse/admin/v1/federation/confirm", post(confirm_federation))
        .route("/_synapse/admin/v1/federation/pending", get(list_pending_federation))
        .route("/_synapse/admin/v1/federation/blacklist", get(get_blacklist))
        .route("/_synapse/admin/v1/federation/blacklist/{server_name}", post(add_to_blacklist))
        .route("/_synapse/admin/v1/federation/blacklist/{server_name}", delete(remove_from_blacklist))
        .route("/_synapse/admin/v1/federation/cache", get(get_federation_cache))
        .route("/_synapse/admin/v1/federation/cache/{key}", delete(delete_federation_cache_entry))
        .route("/_synapse/admin/v1/federation/cache/clear", post(clear_federation_cache))
}

/// The `RewriteRequest` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RewriteRequest {
    /// The `from` field.
    pub from: String,
    /// The `to` field.
    pub to: String,
}

/// The `ResolveRequest` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveRequest {
    /// The `server_name` field.
    pub server_name: String,
}

/// The `ConfirmRequest` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmRequest {
    /// The `server_name` field.
    pub server_name: String,
    /// The `accept` field.
    pub accept: bool,
}

/// The `ListPendingQuery` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListPendingQuery {
    /// The `limit` field.
    pub limit: Option<i32>,
    /// The `from` field.
    pub from: Option<String>,
}

/// The `BlacklistQuery` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlacklistQuery {
    /// The `limit` field.
    pub limit: Option<i32>,
    /// The `from` field.
    pub from: Option<String>,
}

/// `POST …/federation/blacklist/{server_name}` 的**可选**请求体。
///
/// - `server_name` 走**路径参数**、`block_type` 由路由固定为 `blacklist` ⇒ body 只留下面两个可选项；
///   这里故意**不加** `#[serde(deny_unknown_fields)]`（与本文件其他 body 结构体不同）：
///   body 里若顺带带了 `server_name` / `block_type`，应当被忽略而不是 400 —— 路径才是权威。
/// - 整个 body 也是可选的：SDK 只在有 `reason` 时才发 body
///   （`admin-federation-manager.ts` 的 `reason ? { reason } : undefined`），
///   且无 body 时它**不会**设 `Content-Type: application/json` ⇒ `Option<Json<..>>` 取到 `None`。
///   若写成必选的 `Json<..>`，那条"不带 body"的调用会直接 415。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddBlacklistBody {
    /// The `reason` field.
    pub reason: Option<String>,
    /// The `expires_in_days` field.
    pub expires_in_days: Option<i32>,
}

#[cfg(test)]
mod cursor_tests {
    use super::{decode_pending_federation_cursor, encode_pending_federation_cursor};

    #[test]
    fn test_pending_federation_cursor_round_trip() {
        let cursor = encode_pending_federation_cursor(&synapse_services::admin::PendingFederationCursor {
            updated_ts: 1_700_000_000_000,
            server_name: "matrix.example.com".to_string(),
        });
        assert_eq!(
            decode_pending_federation_cursor(Some(&cursor)),
            Some(synapse_services::admin::PendingFederationCursor {
                updated_ts: 1_700_000_000_000,
                server_name: "matrix.example.com".to_string(),
            })
        );
    }

    #[test]
    fn test_pending_federation_cursor_rejects_invalid_value() {
        assert_eq!(decode_pending_federation_cursor(Some("bad-cursor")), None);
        assert_eq!(decode_pending_federation_cursor(Some("123|")), None);
    }
}

/// The `DestinationsQuery` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationsQuery {
    /// The `limit` field.
    pub limit: Option<i32>,
    /// The `from` field.
    pub from: Option<String>,
    /// The `offset` field.
    pub offset: Option<i64>,
}

fn validate_destinations_query(
    query: &DestinationsQuery,
) -> Result<(i32, Option<synapse_services::admin::DestinationCursor>), ApiError> {
    let limit = synapse_common::pagination::clamp_page_limit(query.limit.map(i64::from), 100, 500) as i32;
    let cursor = decode_destination_cursor(query.from.as_deref());

    if query.offset.unwrap_or(0) > 0 {
        return Err(ApiError::bad_request(
            "Legacy offset pagination is no longer supported; use from cursor".to_string(),
        ));
    }
    if query.from.is_some() && cursor.is_none() {
        return Err(ApiError::bad_request("Invalid destination pagination cursor".to_string()));
    }

    Ok((limit, cursor))
}

/// See [`get_destinations`].
#[axum::debug_handler]
pub async fn get_destinations(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixQuery(query): MatrixQuery<DestinationsQuery>,
) -> Result<Json<Value>, ApiError> {
    let (limit, cursor) = validate_destinations_query(&query)?;

    let (destinations, total, next_batch) = ctx.admin_federation_service.list_destinations(limit, cursor).await?;

    Ok(Json(json!({
        "destinations": destinations,
        "total": total,
        "total_count": total,
        "next_batch": next_batch.as_ref().map(encode_destination_cursor),
    })))
}

/// See [`get_destination`].
#[axum::debug_handler]
pub async fn get_destination(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(destination): MatrixPath<ServerName>,
) -> Result<Json<Value>, ApiError> {
    match ctx.admin_federation_service.get_destination(&destination).await? {
        Some(row) => Ok(Json(json!(row))),
        None => Err(ApiError::not_found("Destination not found".to_string())),
    }
}

/// See [`reset_connection`].
#[axum::debug_handler]
pub async fn reset_connection(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(destination): MatrixPath<ServerName>,
) -> Result<Json<Value>, ApiError> {
    ctx.admin_federation_service.reset_connection(&destination).await?;
    Ok(Json(json!({})))
}

/// See [`delete_destination`].
#[axum::debug_handler]
pub async fn delete_destination(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(destination): MatrixPath<ServerName>,
) -> Result<Json<Value>, ApiError> {
    ctx.admin_federation_service.delete_destination(&destination).await?;
    Ok(Json(json!({})))
}

/// Query parameters accepted by [`get_destination_rooms`].
///
/// `from` is a plain offset (the SDK sends the `next_batch` value straight
/// back). `limit` is clamped to the platform pagination bounds; a non-numeric
/// value is rejected by the typed extractor with `400`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationRoomsQuery {
    /// The `from` offset field.
    pub from: Option<i64>,
    /// The `limit` field.
    pub limit: Option<i64>,
}

/// See [`get_destination_rooms`].
#[axum::debug_handler]
pub async fn get_destination_rooms(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(destination): MatrixPath<ServerName>,
    MatrixQuery(query): MatrixQuery<DestinationRoomsQuery>,
) -> Result<Json<Value>, ApiError> {
    let room_list = ctx.admin_federation_service.get_destination_rooms(&destination).await?;
    let total = room_list.len();

    let limit = query.limit.unwrap_or(100).clamp(MIN_PAGINATION_LIMIT, MAX_PAGINATION_LIMIT);
    let offset = query.from.unwrap_or(0);
    if offset < 0 {
        return Err(ApiError::invalid_param("from must be a non-negative offset"));
    }

    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(total);
    let take = usize::try_from(limit).unwrap_or(0);
    let end = start.saturating_add(take).min(total);
    let page: Vec<String> = room_list[start..end].to_vec();

    let next_batch = if end < total { Some(end.to_string()) } else { None };

    Ok(Json(json!({ "rooms": page, "total": total, "next_batch": next_batch })))
}

/// See [`rewrite_federation`].
#[axum::debug_handler]
pub async fn rewrite_federation(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixJson(body): MatrixJson<RewriteRequest>,
) -> Result<Json<Value>, ApiError> {
    let from_server = &body.from;
    let to_server = &body.to;
    let rooms_count = ctx.admin_federation_service.rewrite_federation(from_server, to_server, &admin.user_id).await?;

    info!(
        "Federation rewrite from {} to {}: {} rooms affected by {}",
        from_server, to_server, rooms_count, admin.user_id
    );

    Ok(Json(json!({
        "from": from_server,
        "to": to_server,
        "rewritten": true,
        "rooms_affected": rooms_count,
        "rewritten_by": admin.user_id
    })))
}

/// See [`resolve_federation`].
#[axum::debug_handler]
pub async fn resolve_federation(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixJson(body): MatrixJson<ResolveRequest>,
) -> Result<Json<Value>, ApiError> {
    let server_name = &body.server_name;
    let result = ctx.admin_federation_service.resolve_federation(server_name).await?;

    info!("Federation resolve for {}: resolved={}, blacklisted={}", server_name, result.resolved, result.blacklisted);

    Ok(Json(json!({
        "server_name": server_name,
        "resolved": result.resolved,
        "blacklisted": result.blacklisted,
        "in_destinations": result.in_destinations,
        "resolved_by": admin.user_id
    })))
}

/// See [`confirm_federation`].
#[axum::debug_handler]
pub async fn confirm_federation(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixJson(body): MatrixJson<ConfirmRequest>,
) -> Result<Json<Value>, ApiError> {
    let result =
        ctx.admin_federation_service.confirm_federation(&body.server_name, body.accept, &admin.user_id).await?;

    info!(
        "Federation admission {} for server '{}' by admin '{}'",
        if body.accept { "accepted" } else { "rejected" },
        body.server_name,
        admin.user_id
    );

    Ok(Json(json!({
        "server_name": body.server_name,
        "status": result.status,
        "previous_status": result.previous_status,
        "updated_ts": result.updated_ts,
        "confirmed_by": admin.user_id
    })))
}

/// See [`list_pending_federation`].
#[axum::debug_handler]
pub async fn list_pending_federation(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixQuery(query): MatrixQuery<ListPendingQuery>,
) -> Result<Json<Value>, ApiError> {
    // 两端都要夹：裸 `.min(500)` 会让 `?limit=-1` 变成 PostgreSQL 的负 LIMIT 报错。
    let limit = synapse_common::pagination::clamp_page_limit(query.limit.map(i64::from), 100, 500) as i32;
    let cursor = decode_pending_federation_cursor(query.from.as_deref());
    let (list, total, next_batch) = ctx.admin_federation_service.list_pending_federation(limit, cursor).await?;
    let next_batch = next_batch.as_ref().map(encode_pending_federation_cursor);

    Ok(Json(json!({
        "servers": list,
        "total": total,
        "limit": limit,
        "next_batch": next_batch
    })))
}

/// See [`get_blacklist`].
#[axum::debug_handler]
pub async fn get_blacklist(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixQuery(query): MatrixQuery<BlacklistQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = query.limit.unwrap_or(100).clamp(MIN_PAGINATION_LIMIT as i32, MAX_PAGINATION_LIMIT as i32);
    let from = decode_federation_blacklist_cursor(query.from.as_deref());

    if query.from.is_some() && from.is_none() {
        return Err(ApiError::bad_request("Invalid from cursor".to_string()));
    }

    let (blacklist, next_batch) = ctx.federation_blacklist_service.get_blacklist(limit, from).await?;

    let list: Vec<Value> = blacklist
        .iter()
        .map(|row| {
            json!({
                "server_name": row.server_name,
                "added_at": row.created_ts.unwrap_or(0),
                "reason": row.reason
            })
        })
        .collect();

    Ok(Json(json!({
        "blacklist": list,
        "total": list.len(),
        "next_batch": next_batch
    })))
}

/// See [`add_to_blacklist`].
#[axum::debug_handler]
pub async fn add_to_blacklist(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(server_name): MatrixPath<ServerName>,
    body: Option<MatrixJson<AddBlacklistBody>>,
) -> Result<Json<Value>, ApiError> {
    // ⚠️ 2026-10-16 修复：这里原先**没有** body 提取器 ⇒ `reason` / `expires_in_days`
    // 被静默丢弃，而 `GET …/federation/blacklist` 会回传 `reason`（写入丢、读取回）。
    let AddBlacklistBody { reason, expires_in_days } = body.map(|MatrixJson(body)| body).unwrap_or_default();
    ctx.admin_federation_service.add_to_blacklist(&server_name, &admin.user_id, reason, expires_in_days).await?;
    Ok(Json(json!({})))
}

/// See [`remove_from_blacklist`].
#[axum::debug_handler]
pub async fn remove_from_blacklist(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(server_name): MatrixPath<ServerName>,
) -> Result<Json<Value>, ApiError> {
    ctx.admin_federation_service.remove_from_blacklist(&server_name, &admin.user_id).await?;
    Ok(Json(json!({})))
}

/// See [`get_federation_cache`].
#[axum::debug_handler]
pub async fn get_federation_cache(_admin: AdminUser, State(ctx): State<AdminContext>) -> Result<Json<Value>, ApiError> {
    let entries = ctx.admin_federation_service.get_federation_cache().await?;

    Ok(Json(json!({ "cache": entries, "total": entries.len() })))
}

/// See [`delete_federation_cache_entry`].
#[axum::debug_handler]
pub async fn delete_federation_cache_entry(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(key): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    ctx.admin_federation_service.delete_federation_cache_entry(&key).await?;
    Ok(Json(json!({})))
}

/// See [`clear_federation_cache`].
#[axum::debug_handler]
pub async fn clear_federation_cache(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
) -> Result<Json<Value>, ApiError> {
    let deleted = ctx.admin_federation_service.clear_federation_cache().await?;
    Ok(Json(json!({ "deleted": deleted })))
}

#[cfg(test)]
mod destinations_query_tests {
    use super::{validate_destinations_query, DestinationsQuery};

    #[test]
    fn rejects_legacy_offset_pagination() {
        let query = DestinationsQuery { limit: Some(50), from: None, offset: Some(10) };

        let err = validate_destinations_query(&query).expect_err("legacy offset must be rejected");
        assert!(err.to_string().contains("Legacy offset pagination"));
    }

    #[test]
    fn rejects_invalid_from_cursor() {
        let query = DestinationsQuery { limit: Some(50), from: Some("bad-cursor".to_string()), offset: None };

        let err = validate_destinations_query(&query).expect_err("invalid cursor must be rejected");
        assert!(err.to_string().contains("Invalid destination pagination cursor"));
    }

    #[test]
    fn accepts_valid_cursor() {
        let query =
            DestinationsQuery { limit: Some(50), from: Some("v1|matrix.example.com".to_string()), offset: Some(0) };

        let (limit, cursor) = validate_destinations_query(&query).expect("cursor should be accepted");
        assert_eq!(limit, 50);
        assert_eq!(cursor.expect("cursor should exist").server_name, "matrix.example.com");
    }
}
