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
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::types::UserId;
use synapse_common::ApiError;
use synapse_common::{MAX_PAGINATION_LIMIT, MIN_PAGINATION_LIMIT};
use synapse_services::registration_token_service::decode_registration_token_cursor;

/// See [`create_token_router`].
pub fn create_token_router() -> Router<crate::routes::AppState> {
    Router::new()
        .route("/_synapse/admin/v1/registration_tokens", get(get_registration_tokens))
        .route("/_synapse/admin/v1/registration_tokens", post(create_registration_token))
        .route("/_synapse/admin/v1/registration_tokens/{token}", get(get_registration_token))
        .route("/_synapse/admin/v1/registration_tokens/{token}", delete(delete_registration_token))
        .route("/_synapse/admin/v1/registration_tokens/{token}", post(update_registration_token))
        .route("/_synapse/admin/v1/users/{user_id}/tokens", get(get_user_tokens))
        .route("/_synapse/admin/v1/users/{user_id}/tokens/{token_id}", delete(delete_user_token))
        .route("/_synapse/admin/v1/users/{user_id}/refresh_tokens", get(get_user_refresh_tokens))
        .route("/_synapse/admin/v1/users/{user_id}/refresh_tokens/{token_id}", delete(delete_refresh_token))
}

async fn ensure_user_exists(ctx: &AdminContext, user_id: &str) -> Result<(), ApiError> {
    let user = ctx.account_identity_service.get_user_by_identifier(user_id).await?;

    if user.is_none() {
        return Err(ApiError::not_found("User not found".to_string()));
    }

    Ok(())
}

/// The `CreateTokenRequest` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTokenRequest {
    /// The `token` field.
    pub token: Option<String>,
    /// The `uses_allowed` field.
    pub uses_allowed: Option<i32>,
    /// The `expiry_time` field.
    pub expiry_time: Option<i64>,
    /// The `length` field.
    pub length: Option<usize>,
}

/// The `UpdateTokenRequest` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateTokenRequest {
    /// The `uses_allowed` field.
    pub uses_allowed: Option<i32>,
    /// The `expiry_time` field.
    pub expiry_time: Option<i64>,
}

/// The `RegistrationTokenListQuery` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistrationTokenListQuery {
    /// The `limit` field.
    pub limit: Option<i64>,
    /// The `from` field.
    pub from: Option<String>,
}

/// See [`get_registration_tokens`].
#[axum::debug_handler]
pub async fn get_registration_tokens(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixQuery(query): MatrixQuery<RegistrationTokenListQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = query.limit.unwrap_or(100).clamp(MIN_PAGINATION_LIMIT, MAX_PAGINATION_LIMIT);
    let from = decode_registration_token_cursor(query.from.as_deref());

    if query.from.is_some() && from.is_none() {
        return Err(ApiError::bad_request("Invalid from cursor".to_string()));
    }

    let (tokens, next_batch) = ctx.registration_token_service.get_all_tokens(limit, from).await?;

    let token_list: Vec<Value> = tokens
        .iter()
        .map(|row| {
            let max_uses = row.max_uses;
            let uses_allowed = if max_uses == 0 { None } else { Some(max_uses) };
            json!({
                "token": row.token,
                "uses_allowed": uses_allowed,
                "pending": 0,
                "completed": row.uses_count,
                "expiry_time": row.expires_at,
                "created_ts": row.created_ts
            })
        })
        .collect();

    Ok(Json(json!({
        "registration_tokens": token_list,
        "next_batch": next_batch
    })))
}

/// See [`create_registration_token`].
#[axum::debug_handler]
pub async fn create_registration_token(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixJson(body): MatrixJson<CreateTokenRequest>,
) -> Result<Json<Value>, ApiError> {
    let token = body.token.unwrap_or_else(|| synapse_common::random_string(body.length.unwrap_or(16)));
    let max_uses = body.uses_allowed.unwrap_or(0);
    let registration_token = ctx
        .admin_token_service
        .create_registration_token(Some(token), max_uses, body.expiry_time, &admin.user_id)
        .await?;

    Ok(Json(json!({
        "token": registration_token.token,
        "uses_allowed": if registration_token.max_uses == 0 { None } else { Some(registration_token.max_uses) },
        "pending": 0,
        "completed": registration_token.uses_count,
        "expiry_time": registration_token.expires_at,
        "created_ts": registration_token.created_ts
    })))
}

/// See [`get_registration_token`].
#[axum::debug_handler]
pub async fn get_registration_token(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(token): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    let result = ctx.admin_token_service.get_registration_token(&token).await?;

    match result {
        Some(row) => Ok(Json(json!({
            "token": &row.token,
            "uses_allowed": if row.max_uses == 0 { None } else { Some(row.max_uses) },
            "pending": 0,
            "completed": row.uses_count,
            "expiry_time": row.expires_at,
            "created_ts": row.created_ts
        }))),
        None => Err(ApiError::not_found("Token not found".to_string())),
    }
}

/// See [`delete_registration_token`].
#[axum::debug_handler]
pub async fn delete_registration_token(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(token): MatrixPath<String>,
) -> Result<Json<Value>, ApiError> {
    ctx.admin_token_service.delete_registration_token(&token).await?;

    Ok(Json(json!({})))
}

/// See [`update_registration_token`].
#[axum::debug_handler]
pub async fn update_registration_token(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(token): MatrixPath<String>,
    MatrixJson(body): MatrixJson<UpdateTokenRequest>,
) -> Result<Json<Value>, ApiError> {
    let row = ctx.admin_token_service.update_registration_token(&token, body.uses_allowed, body.expiry_time).await?;

    Ok(Json(json!({
        "token": &row.token,
        "uses_allowed": if row.max_uses == 0 { None } else { Some(row.max_uses) },
        "pending": 0,
        "completed": row.uses_count,
        "expiry_time": row.expires_at,
        "created_ts": row.created_ts
    })))
}

/// See [`get_user_tokens`].
#[axum::debug_handler]
pub async fn get_user_tokens(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    ensure_user_exists(&ctx, &user_id).await?;

    let tokens = ctx.admin_token_service.get_user_access_tokens(&user_id).await?;

    let token_list: Vec<Value> = tokens
        .iter()
        .map(|row| {
            json!({
                "id": row.id,
                "device_id": row.device_id,
                "created_ts": row.created_ts,
                "expires_at": row.expires_at,
                "is_revoked": row.is_revoked
            })
        })
        .collect();

    Ok(Json(json!({ "tokens": token_list, "total": token_list.len() })))
}

/// See [`delete_user_token`].
#[axum::debug_handler]
pub async fn delete_user_token(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath((user_id, token_id)): MatrixPath<(UserId, i64)>,
) -> Result<Json<Value>, ApiError> {
    ensure_user_exists(&ctx, user_id.as_str()).await?;

    // 删除访问 token 等价于吊销会话：目标是管理员时与 refresh token 一样要求 super_admin。
    super::ensure_super_admin_when_target_user_is_admin(&ctx, user_id.as_str(), &admin).await?;

    ctx.admin_token_service.delete_user_access_token(user_id.as_str(), token_id).await?;

    Ok(Json(json!({})))
}

/// See [`get_user_refresh_tokens`].
#[axum::debug_handler]
pub async fn get_user_refresh_tokens(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    ensure_user_exists(&ctx, &user_id).await?;

    let tokens = ctx.admin_token_service.get_user_refresh_tokens(&user_id).await?;

    let token_list: Vec<Value> = tokens
        .iter()
        .map(|row| {
            json!({
                "id": row.id,
                "device_id": row.device_id,
                "created_ts": row.created_ts,
                "expires_at": row.expires_at,
                "is_revoked": row.is_revoked
            })
        })
        .collect();

    Ok(Json(json!({ "refresh_tokens": token_list, "total": token_list.len() })))
}

/// See [`delete_refresh_token`].
#[axum::debug_handler]
pub async fn delete_refresh_token(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath((user_id, token_id)): MatrixPath<(UserId, i64)>,
) -> Result<Json<Value>, ApiError> {
    ensure_user_exists(&ctx, user_id.as_str()).await?;

    // 吊销 super_admin 的 refresh token 会让其会话无法续期（踢下线的一半效果）。
    super::ensure_super_admin_when_target_user_is_admin(&ctx, user_id.as_str(), &admin).await?;

    ctx.admin_token_service.delete_refresh_token(user_id.as_str(), token_id).await?;

    Ok(Json(json!({})))
}
