use super::audit::{audit_user_write, record_audit_event, resolve_request_id};
use crate::routes::context::AdminContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::AdminUser;
use crate::routes::AppState;
use crate::routes::MatrixJson;
use axum::{
    extract::State,
    http::HeaderMap,
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::types::UserId;
use synapse_common::ApiError;
use synapse_common::{MAX_PAGINATION_LIMIT, MIN_PAGINATION_LIMIT};
use synapse_services::admin_user_service::{decode_user_cursor, encode_user_cursor, AdminUserCursor};
use synapse_services::user_service::User as AdminUserRecord;
use validator::Validate;

mod device_admin;
mod helpers;
pub use device_admin::{delete_user_device_admin, delete_user_device_admin_compat, login_as_user};
use helpers::{log_admin_user_action_error, resolve_user};

/// Request body for [`set_admin`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetAdminRequest {
    /// Whether the target user should be an administrator.
    pub admin: bool,
}

/// See [`create_user_router`].
pub fn create_user_router() -> Router<crate::routes::AppState> {
    Router::new()
        .route("/_synapse/admin/v1/users", get(get_users))
        .route("/_synapse/admin/v1/users/{user_id}", get(get_user))
        .route("/_synapse/admin/v1/users/{user_id}", delete(delete_user))
        .route(
            "/_synapse/admin/v1/users/{user_id}/admin",
            get(get_admin_status).put(set_admin),
        )
        .route("/_synapse/admin/v1/users/{user_id}/evict", post(evict_user))
        .route(
            "/_synapse/admin/v1/users/{user_id}/deactivate",
            post(deactivate_user),
        )
        // B-32: upstream keeps the legacy `deactivate/{user_id}` path (Element
        // Admin and other tooling still call it); dispatch to the same handler.
        .route(
            "/_synapse/admin/v1/deactivate/{user_id}",
            post(deactivate_user),
        )
        .route(
            "/_synapse/admin/v1/users/{user_id}/password",
            post(reset_user_password),
        )
        .route(
            "/_synapse/admin/v1/users/{user_id}/rooms",
            get(get_user_rooms_admin),
        )
        .route(
            "/_synapse/admin/v1/users/{user_id}/login",
            post(login_as_user),
        )
        .route(
            "/_synapse/admin/v1/users/{user_id}/logout",
            post(logout_user_devices),
        )
        .route(
            "/_synapse/admin/v1/users/{user_id}/devices",
            get(get_user_devices_admin),
        )
        .route(
            "/_synapse/admin/v1/users/{user_id}/devices/{device_id}",
            delete(delete_user_device_admin),
        )
        .route(
            "/_synapse/admin/v1/users/{user_id}/devices/{device_id}/delete",
            post(delete_user_device_admin_compat),
        )
        .route("/_synapse/admin/v2/users", get(get_users_v2))
        .route("/_synapse/admin/v2/users/{user_id}", get(get_user_v2))
        .route(
            "/_synapse/admin/v2/users/{user_id}",
            put(create_or_update_user_v2),
        )
        .route("/_synapse/admin/v2/users/{user_id}", delete(delete_user))
        .route("/_synapse/admin/v1/user_stats", get(get_user_stats))
        .route(
            "/_synapse/admin/v1/users/{user_id}/stats",
            get(get_single_user_stats),
        )
        // Batch operations
        .route("/_synapse/admin/v1/users/batch", post(batch_create_users))
        .route(
            "/_synapse/admin/v1/users/batch_deactivate",
            post(batch_deactivate_users),
        )
        // User sessions
        .route(
            "/_synapse/admin/v1/user_sessions/{user_id}",
            get(get_user_sessions),
        )
        .route(
            "/_synapse/admin/v1/user_sessions/{user_id}/invalidate",
            post(invalidate_user_sessions),
        )
        // Account details
        .route(
            "/_synapse/admin/v1/account/{user_id}",
            get(get_account_details),
        )
        .route("/_synapse/admin/v1/account/{user_id}", post(update_account))
}

#[axum::debug_handler(state = AppState)]
async fn evict_user(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let user_id = user_id.as_str();
    let user = resolve_user(&ctx, user_id).await?;
    // WEB-15: evicting a super-admin from all rooms is a disruptive privilege action.
    ensure_super_admin_when_target_is_admin(user.is_admin, &admin)?;
    let eviction = ctx.admin_user_service.evict_user_from_joined_rooms(&user.user_id).await?;
    crate::routes::client_access::clear_user_token_bindings_best_effort(&state, &user.user_id).await;
    let failures: Vec<Value> = eviction
        .failures
        .into_iter()
        .map(|failure| {
            json!({
                "room_id": failure.room_id,
                "error": failure.error
            })
        })
        .collect();

    Ok(Json(json!({
        "user_id": user.user_id,
        "rooms_evicted": eviction.joined_rooms.len(),
        "rooms": eviction.joined_rooms,
        "failures": failures
    })))
}

/// The `ResetPasswordBody` struct.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ResetPasswordBody {
    #[validate(length(min = 8, max = 512))]
    #[serde(alias = "newPassword", alias = "new_password")]
    /// The `new_password` field.
    pub new_password: String,
}

/// The `CreateUpdateUserRequest` struct.
#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CreateUpdateUserRequest {
    #[validate(length(max = 255))]
    /// The `displayname` field.
    pub displayname: Option<String>,
    #[validate(length(max = 2048))]
    /// The `avatar_url` field.
    pub avatar_url: Option<String>,
    /// The `admin` field.
    pub admin: Option<bool>,
    /// The `deactivated` field.
    pub deactivated: Option<bool>,
    #[validate(length(max = 255))]
    /// The `user_type` field.
    pub user_type: Option<String>,
    #[validate(length(min = 8, max = 512))]
    /// The `password` field.
    pub password: Option<String>,
}

// Moved to admin/mod.rs
use super::{ensure_super_admin_for_privilege_change, ensure_super_admin_when_target_is_admin};

/// Query parameters accepted by [`get_users`].
///
/// Deliberately **not** `deny_unknown_fields`: the handler used to take a bare
/// `HashMap<String, String>` and ignored unknown parameters.
#[derive(Debug, Default, Deserialize)]
pub struct AdminUsersQuery {
    limit: Option<String>,
    /// 规范参数（上游 `GET /_synapse/admin/v1/users?from=…`）。
    ///
    /// 本服务返回的是 **keyset 游标** `"{created_ts}|{user_id}"`（即上一页响应里的
    /// `next_batch`），不是上游的整数 offset —— 客户端只需原样回传该字符串。
    from: Option<String>,
    /// 历史别名，等价于 `from`（`from` 优先，缺失时回退到它）。
    since: Option<String>,
    offset: Option<String>,
}

/// Query parameters accepted by [`get_user_rooms_admin`].
/// 有意开放未知字段：旧 handler 是 `Query<HashMap>`，忽略未知参数（P2-C 裁决）。
#[derive(Debug, Default, Deserialize)]
pub struct UserRoomsQuery {
    limit: Option<String>,
    from: Option<String>,
}

/// Query parameters accepted by [`get_users_v2`].
/// 有意开放未知字段：旧 handler 是 `Query<HashMap>`，忽略未知参数（P2-C 裁决）。
#[derive(Debug, Default, Deserialize)]
pub struct AdminUsersV2Query {
    limit: Option<String>,
    from: Option<String>,
    offset: Option<String>,
    name: Option<String>,
}

/// See [`get_users`].
#[axum::debug_handler]
pub async fn get_users(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    crate::routes::extractors::MatrixQuery(params): crate::routes::extractors::MatrixQuery<AdminUsersQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = params
        .limit
        .as_deref()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100)
        .clamp(MIN_PAGINATION_LIMIT, MAX_PAGINATION_LIMIT);
    // 规范参数是 `from`；`since` 仅为历史别名保留（`from` 优先）。
    let cursor = decode_user_cursor(params.from.as_deref().or(params.since.as_deref()));

    if params.offset.as_deref().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) > 0 {
        return Err(ApiError::bad_request(
            "Legacy offset pagination is no longer supported; use the from cursor".to_string(),
        ));
    }

    let page = ctx
        .admin_user_service
        .list_users_legacy(
            limit,
            cursor.as_ref().map(|cursor| cursor.created_ts),
            cursor.as_ref().map(|cursor| cursor.user_id.as_str()),
        )
        .await?;
    let users = page.users;
    let total = page.total;

    let user_list: Vec<Value> = users
        .iter()
        .map(|u| {
            json!({
                "name": u.username,
                "is_guest": u.is_guest,
                "admin": u.is_admin,
                "deactivated": u.is_deactivated,
                "displayname": u.displayname,
                "avatar_url": u.avatar_url,
                "created_ts": u.created_ts,
                "user_type": u.user_type
            })
        })
        .collect();

    let next_batch = if users.len() as i64 == limit {
        users
            .last()
            .map(|u| encode_user_cursor(&AdminUserCursor { created_ts: u.created_ts, user_id: u.user_id.clone() }))
    } else {
        None
    };

    Ok(Json(json!({
        "users": user_list,
        "total": total,
        "next_batch": next_batch
    })))
}

#[axum::debug_handler]
async fn get_user(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let user = ctx.user_service.get_user_by_identifier(&user_id).await?;

    match user {
        Some(u) => Ok(Json(json!({
            "name": u.username,
            "is_guest": u.is_guest,
            "admin": u.is_admin,
            "deactivated": u.is_deactivated,
            "displayname": u.displayname,
            "avatar_url": u.avatar_url,
            "created_ts": u.created_ts,
            "user_type": u.user_type
        }))),
        None => Err(ApiError::not_found("User not found".to_string())),
    }
}

#[axum::debug_handler(state = AppState)]
async fn delete_user(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    MatrixPath(user_id): MatrixPath<UserId>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;

    // 硬删账号是"可用性族"里最彻底的一步：删掉 super_admin 既能让他消失，也能在部分
    // 部署里把 localpart 重新放出来。与改密码同一守卫——见文档 §4.2。
    ensure_super_admin_when_target_is_admin(user.is_admin, &admin)?;

    tracing::info!(
        admin_user = %admin.user_id,
        target_user = %user.user_id,
        "Admin deleting user"
    );

    ctx.admin_user_service
        .delete_user(&user.user_id)
        .await
        .map_err(|e| log_admin_user_action_error(&admin.user_id, &user.user_id, "delete_user", e))?;
    crate::routes::client_access::clear_user_token_bindings_best_effort(&state, &user.user_id).await;

    // 记录审计日志
    let request_id = resolve_request_id(&headers);
    if let Err(e) = record_audit_event(
        &ctx,
        &admin.user_id,
        "delete_user",
        "user",
        &user.user_id,
        request_id,
        json!({
            "admin_role": admin.role,
            "target_user": user.user_id,
        }),
    )
    .await
    {
        tracing::warn!("Failed to record audit event: {}", e);
    }

    tracing::info!(
        admin_user = %admin.user_id,
        target_user = %user.user_id,
        "User deleted successfully"
    );

    Ok(Json(json!({
        "user_id": user.user_id,
        "deleted": true
    })))
}

/// See [`get_admin_status`].
#[axum::debug_handler]
pub async fn get_admin_status(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;

    Ok(Json(json!({ "admin": user.is_admin })))
}

/// See [`set_admin`].
#[axum::debug_handler]
pub async fn set_admin(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
    headers: HeaderMap,
    MatrixJson(body): MatrixJson<SetAdminRequest>,
) -> Result<Json<Value>, ApiError> {
    ensure_super_admin_for_privilege_change(&admin)?;

    let admin_status = body.admin;

    let user = resolve_user(&ctx, &user_id).await?;

    tracing::info!(
        admin_user = %admin.user_id,
        target_user = %user.user_id,
        admin_status = admin_status,
        "Admin changing user admin status"
    );

    ctx.admin_user_service.set_admin_status(&user.user_id, admin_status).await.map_err(|e| {
        tracing::error!(
            admin_user = %admin.user_id,
            target_user = %user.user_id,
            error = %e,
            "Failed to set admin status"
        );
        e
    })?;
    ctx.cache.set(&format!("user:admin:{}", user.user_id), admin_status, 3600).await?;

    // 记录审计日志
    let request_id = resolve_request_id(&headers);
    if let Err(e) = record_audit_event(
        &ctx,
        &admin.user_id,
        "set_admin_status",
        "user",
        &user.user_id,
        request_id,
        json!({
            "admin_role": admin.role,
            "target_user": user.user_id,
            "admin_status": admin_status,
        }),
    )
    .await
    {
        tracing::warn!("Failed to record audit event: {}", e);
    }

    tracing::info!(
        admin_user = %admin.user_id,
        target_user = %user.user_id,
        admin_status = admin_status,
        "Admin status changed successfully"
    );

    Ok(Json(json!({ "success": true })))
}

/// See [`deactivate_user`].
#[axum::debug_handler(state = AppState)]
pub async fn deactivate_user(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    MatrixPath(user_id): MatrixPath<UserId>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;
    // A4 (API 路由审计 2026-09-04): 拒绝 admin 停用自己——单 admin 部署会失去全部管理
    // 能力且无回退。用规范化后的 user_id 比较，避免大小写/别名路径绕过自停用守卫。
    if admin.user_id == user.user_id {
        return Err(ApiError::bad_request(
            "Cannot deactivate your own admin account; ask another admin to perform this action".to_string(),
        ));
    }

    // 停用管理员同样是"可用性族"：单 super_admin 部署里被停用后无人能恢复。
    ensure_super_admin_when_target_is_admin(user.is_admin, &admin)?;

    // P2 #33: 审计日志 - deactivate_user 操作
    tracing::warn!(
        action = "admin.deactivate_user",
        admin_user_id = %admin.user_id,
        target_user_id = %user.user_id,
        timestamp_ms = current_timestamp_millis(),
        "Admin deactivate user operation"
    );

    tracing::info!(
        admin_user = %admin.user_id,
        target_user = %user.user_id,
        "Admin deactivating user"
    );

    ctx.credential_auth
        .deactivate_user(&user.user_id)
        .await
        .map_err(|e| log_admin_user_action_error(&admin.user_id, &user.user_id, "deactivate_user", e))?;
    crate::routes::client_access::clear_user_token_bindings_best_effort(&state, &user.user_id).await;

    // 记录审计日志
    let request_id = resolve_request_id(&headers);
    if let Err(e) = record_audit_event(
        &ctx,
        &admin.user_id,
        "deactivate_user",
        "user",
        &user.user_id,
        request_id,
        json!({
            "admin_role": admin.role,
            "target_user": user.user_id,
        }),
    )
    .await
    {
        tracing::warn!("Failed to record audit event: {}", e);
    }

    tracing::info!(
        admin_user = %admin.user_id,
        target_user = %user.user_id,
        "User deactivated successfully"
    );

    Ok(Json(json!({ "id_server_unbind_result": "success" })))
}

/// See [`reset_user_password`].
#[axum::debug_handler(state = AppState)]
pub async fn reset_user_password(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    MatrixPath(user_id): MatrixPath<UserId>,
    MatrixJson(body): MatrixJson<ResetPasswordBody>,
) -> Result<Json<Value>, ApiError> {
    ctx.validator.validate_password(&body.new_password)?;

    let user = resolve_user(&ctx, &user_id).await?;
    ensure_super_admin_when_target_is_admin(user.is_admin, &admin)?;

    // P2 #33: 审计日志 - reset_password 操作
    tracing::warn!(
        action = "admin.reset_password",
        admin_user_id = %admin.user_id,
        target_user_id = %user.user_id,
        timestamp_ms = current_timestamp_millis(),
        "Admin reset user password operation"
    );

    // Admin-initiated reset: always revoke all sessions (logout_devices=true).
    // This is intentional — an admin resetting a user's password must force
    // re-auth on all their devices.
    ctx.registration_service.change_password(&user.user_id, None, &body.new_password, None, true).await?;
    crate::routes::client_access::clear_user_token_bindings_best_effort(&state, &user.user_id).await;

    Ok(Json(json!({})))
}

/// See [`get_user_rooms_admin`].
#[axum::debug_handler]
pub async fn get_user_rooms_admin(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
    crate::routes::extractors::MatrixQuery(params): crate::routes::extractors::MatrixQuery<UserRoomsQuery>,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;

    let limit =
        synapse_common::pagination::clamp_page_limit(params.limit.as_deref().and_then(|v| v.parse().ok()), 100, 500);
    let from = params.from.as_deref();

    let room_ids = ctx.admin_user_service.get_user_rooms_paginated(&user.user_id, limit, from).await?;

    let next_batch = if room_ids.len() as i64 == limit { room_ids.last().cloned() } else { None };

    Ok(Json(json!({
        "joined_rooms": room_ids,
        "total": room_ids.len(),
        "next_batch": next_batch
    })))
}

/// See [`get_user_devices_admin`].
#[axum::debug_handler]
pub async fn get_user_devices_admin(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;
    let devices = ctx.admin_user_service.get_user_devices(&user.user_id).await?;

    let device_list: Vec<Value> = devices
        .iter()
        .map(|d| {
            json!({
                "device_id": d.device_id,
                "display_name": d.display_name,
                "last_seen_ts": d.last_seen_ts,
                "last_seen_ip": d.last_seen_ip
            })
        })
        .collect();

    Ok(Json(json!({
        "devices": device_list,
        "total": device_list.len()
    })))
}

/// See [`logout_user_devices`].
#[axum::debug_handler(state = AppState)]
pub async fn logout_user_devices(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;

    // 把 super_admin 全端踢下线并清掉其设备密钥：可让唯一的超级管理员再也连不上，
    // 且会丢 OTK/密钥材料。与改密码同一守卫——见文档 §4.2。
    ensure_super_admin_when_target_is_admin(user.is_admin, &admin)?;

    let device_count = ctx.admin_user_service.get_user_device_count(&user.user_id).await?;

    // 通过 auth_service 走完整的会话撤销链：access token 黑名单、
    // refresh token 全量吊销、设备清理、logout_all 标记 —
    // 直接 DELETE FROM devices 会留下可继续换发新 access token 的 refresh token。
    ctx.token_auth.logout_all(&user.user_id).await?;
    crate::routes::client_access::clear_user_token_bindings_best_effort(&state, &user.user_id).await;

    // B-4：踢下线同样要清密钥材料，否则被踢的设备仍能被 /keys/query 查到、被 /keys/claim 取到 OTK。
    if let Err(err) = ctx.device_keys_service.purge_all_device_keys(&user.user_id).await {
        tracing::error!(
            user_id = %user.user_id,
            "管理员踢下线后清理密钥失败（密钥会残留在库中）: {err}"
        );
        return Err(err);
    }

    Ok(Json(json!({
        "devices_deleted": device_count
    })))
}

/// See [`get_users_v2`].
#[axum::debug_handler]
pub async fn get_users_v2(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    crate::routes::extractors::MatrixQuery(params): crate::routes::extractors::MatrixQuery<AdminUsersV2Query>,
) -> Result<Json<Value>, ApiError> {
    let limit = params
        .limit
        .as_deref()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100)
        .clamp(MIN_PAGINATION_LIMIT, MAX_PAGINATION_LIMIT);
    let cursor = decode_user_cursor(params.from.as_deref());

    if params.offset.as_deref().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) > 0 {
        return Err(ApiError::bad_request(
            "Legacy offset pagination is no longer supported; use from cursor".to_string(),
        ));
    }

    let page = ctx.admin_user_service.list_users_v2(limit, cursor, params.name.as_deref()).await?;

    let users: Vec<Value> = page
        .users
        .iter()
        .map(|user| {
            json!({
                "name": user.user_id,
                "user_id": user.user_id,
                "creation_ts": user.created_ts,
                "admin": user.is_admin,
                "is_guest": user.is_guest,
                "user_type": user.user_type,
                "deactivated": user.is_deactivated,
                "displayname": user.displayname,
                "avatar_url": user.avatar_url
            })
        })
        .collect();

    Ok(Json(json!({
        "users": users,
        "total": page.total,
        "next_token": page.next_token
    })))
}

/// See [`get_user_v2`].
#[axum::debug_handler]
pub async fn get_user_v2(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let user = ctx.admin_user_service.get_user_v2(&user_id).await?;

    match user {
        Some(details) => {
            let device_list: Vec<Value> = details
                .devices
                .iter()
                .map(|d| {
                    json!({
                        "device_id": d.device_id,
                        "display_name": d.display_name,
                        "last_seen_ts": d.last_seen_ts
                    })
                })
                .collect();

            Ok(Json(json!({
                "name": details.user.user_id,
                "user_id": details.user.user_id,
                "is_guest": details.user.is_guest,
                "admin": details.user.is_admin,
                "deactivated": details.user.is_deactivated,
                "displayname": details.user.displayname,
                "avatar_url": details.user.avatar_url,
                "created_ts": details.user.created_ts,
                "user_type": details.user.user_type,
                "devices": device_list,
                "threepids": [],
                "external_ids": []
            })))
        }
        None => Err(ApiError::not_found("User not found".to_string())),
    }
}

/// See [`create_or_update_user_v2`].
#[axum::debug_handler]
pub async fn create_or_update_user_v2(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
    headers: HeaderMap,
    MatrixJson(body): MatrixJson<CreateUpdateUserRequest>,
) -> Result<Json<Value>, ApiError> {
    if body.admin.is_some() || body.user_type.is_some() {
        ensure_super_admin_for_privilege_change(&admin)?;
    }
    // 与服务层一致解析裸用户名；改密/停用管理员目标要求 super_admin，防止绕过守卫。
    let existing_target = ctx.user_service.get_user_by_identifier(&user_id).await?;
    if body.password.is_some() || body.deactivated.is_some() {
        ensure_super_admin_when_target_is_admin(existing_target.as_ref().is_some_and(|u| u.is_admin), &admin)?;
    }
    let target_user_id = existing_target.as_ref().map_or(user_id.as_str(), |user| user.user_id.as_str());
    ctx.admin_user_service
        .create_or_update_user_v2(
            target_user_id,
            body.displayname.as_deref(),
            body.avatar_url.as_deref(),
            body.admin,
            body.deactivated,
            body.user_type.as_deref(),
            body.password.as_deref(),
        )
        .await?;
    audit_user_write(&ctx, &admin.user_id, "admin.user.create_or_update", target_user_id, &headers, json!({})).await?;
    Ok(Json(json!({})))
}

/// See [`get_user_stats`].
#[axum::debug_handler]
pub async fn get_user_stats(_admin: AdminUser, State(ctx): State<AdminContext>) -> Result<Json<Value>, ApiError> {
    let stats = ctx.admin_user_service.get_user_stats().await?;
    Ok(Json(json!({
        "total_users": stats.total_users,
        "active_users": stats.active_users,
        "admin_users": stats.admin_users,
        "deactivated_users": stats.deactivated_users,
        "guest_users": stats.guest_users,
        "average_rooms_per_user": stats.average_rooms_per_user,
        "user_registration_enabled": ctx.config.server.enable_registration
    })))
}

/// See [`get_single_user_stats`].
#[axum::debug_handler]
pub async fn get_single_user_stats(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let stats = ctx.admin_user_service.get_single_user_stats(&user_id).await?;

    Ok(Json(json!({
        "user_id": stats.user.user_id,
        "rooms_joined": stats.rooms_joined,
        "messages_sent": stats.messages_sent,
        "last_seen_ts": stats.last_seen_ts,
        "creation_ts": stats.user.created_ts,
        "is_admin": stats.user.is_admin,
        "dashboard": {
            "total_rooms": stats.rooms_joined,
            "total_messages": stats.messages_sent,
            "last_seen": stats.last_seen_ts
        }
    })))
}

/// Batch create users
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchCreateUsersRequest {
    /// The `users` field.
    pub users: Vec<BatchCreateUser>,
}

/// The `BatchCreateUser` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchCreateUser {
    /// The `username` field.
    pub username: String,
    /// The `password` field.
    pub password: Option<String>,
    /// The `displayname` field.
    pub displayname: Option<String>,
    /// The `admin` field.
    pub admin: Option<bool>,
}

/// See [`batch_create_users`].
#[axum::debug_handler]
pub async fn batch_create_users(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    headers: HeaderMap,
    MatrixJson(body): MatrixJson<BatchCreateUsersRequest>,
) -> Result<Json<Value>, ApiError> {
    let has_admin_request = body.users.iter().any(|u| u.admin.unwrap_or(false));
    if has_admin_request {
        ensure_super_admin_for_privilege_change(&admin)?;
    }
    let users: Vec<(String, String, Option<String>, bool)> = body
        .users
        .iter()
        .map(|user| {
            (
                user.username.clone(),
                user.password.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                user.displayname.clone(),
                user.admin.unwrap_or(false),
            )
        })
        .collect();
    let result = ctx.admin_user_service.batch_create_users(&users).await?;
    audit_user_write(&ctx, &admin.user_id, "admin.user.batch_create", "batch", &headers, json!({})).await?;
    Ok(Json(json!({
        "created": result.succeeded,
        "failed": result.failed,
        "total": body.users.len()
    })))
}

/// Batch deactivate users
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchDeactivateRequest {
    /// The `users` field.
    pub users: Vec<String>,
    /// The `erase` field.
    pub erase: Option<bool>,
}

/// See [`batch_deactivate_users`].
#[axum::debug_handler(state = AppState)]
pub async fn batch_deactivate_users(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    MatrixJson(body): MatrixJson<BatchDeactivateRequest>,
) -> Result<Json<Value>, ApiError> {
    if body.users.len() > 100 {
        return Err(ApiError::bad_request("Too many users in batch request (max 100)".to_string()));
    }

    // 批量停用对普通 admin 是**有意保留**的运维能力（见文档 §4），但目标里只要有一个
    // 管理员，就必须是 super_admin —— 否则这条批量通道能绕过单条 deactivate 的守卫。
    if admin.role != "super_admin" {
        for target in &body.users {
            super::ensure_super_admin_when_target_user_is_admin(&ctx, target, &admin).await?;
        }
    }

    let result = ctx.admin_user_service.batch_deactivate_users(&body.users).await?;

    // 批量停用同样要终止会话并清理客户端绑定，否则已签发 token 仍可继续使用。
    for target_user_id in &result.succeeded {
        if let Err(error) = ctx.token_auth.logout_all(target_user_id).await {
            tracing::warn!(user_id = %target_user_id, ?error, "批量停用后吊销用户会话失败");
        }
        crate::routes::client_access::clear_user_token_bindings_best_effort(&state, target_user_id).await;
    }

    Ok(Json(json!({
        "deactivated": result.succeeded,
        "failed": result.failed,
        "total": body.users.len()
    })))
}

/// Get user sessions (devices and connections)
#[axum::debug_handler]
pub async fn get_user_sessions(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;

    let devices = ctx.admin_user_service.get_user_devices(&user.user_id).await?;

    let sessions: Vec<Value> = devices
        .iter()
        .map(|d| {
            json!({
                "device_id": d.device_id,
                "display_name": d.display_name,
                "last_seen_ts": d.last_seen_ts,
                "last_seen_ip": d.last_seen_ip,
                "session_id": d.device_id
            })
        })
        .collect();

    Ok(Json(json!({
        "user_id": user.user_id,
        "sessions": sessions,
        "total": sessions.len()
    })))
}

/// Invalidate all user sessions
#[axum::debug_handler(state = AppState)]
pub async fn invalidate_user_sessions(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;

    // 与踢下线同族：批量吊销会话同样能让 super_admin 失去管理能力。
    ensure_super_admin_when_target_is_admin(user.is_admin, &admin)?;

    let canonical_user_id = user.user_id;
    let sessions_removed = ctx.admin_user_service.get_user_device_count(&canonical_user_id).await?;

    ctx.token_auth.logout_all(&canonical_user_id).await?;
    crate::routes::client_access::clear_user_token_bindings_best_effort(&state, &canonical_user_id).await;

    Ok(Json(json!({
        "invalidated": true,
        "sessions_removed": sessions_removed
    })))
}

/// Get account details
#[axum::debug_handler]
pub async fn get_account_details(
    _admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;
    let canonical_user_id = &user.user_id;

    let device_count = ctx.admin_user_service.get_user_device_count(canonical_user_id).await?;

    let room_count = ctx.admin_user_service.get_joined_room_count(canonical_user_id).await?;

    Ok(Json(json!({
        "name": user.username,
        "user_id": user.user_id,
        "displayname": user.displayname,
        "admin": user.is_admin,
        "deactivated": user.is_deactivated,
        "creation_ts": user.created_ts,
        "device_count": device_count,
        "room_count": room_count
    })))
}

/// Update account
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateAccountRequest {
    /// The `displayname` field.
    pub displayname: Option<String>,
    /// The `avatar_url` field.
    pub avatar_url: Option<String>,
    /// The `admin` field.
    pub admin: Option<bool>,
}

/// See [`update_account`].
#[axum::debug_handler]
pub async fn update_account(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    MatrixPath(user_id): MatrixPath<UserId>,
    headers: HeaderMap,
    MatrixJson(body): MatrixJson<UpdateAccountRequest>,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;
    let canonical_user_id = &user.user_id;

    if body.admin.is_some() {
        ensure_super_admin_for_privilege_change(&admin)?;
    }
    ensure_super_admin_when_target_is_admin(user.is_admin, &admin)?;
    ctx.admin_user_service
        .update_account(canonical_user_id, body.displayname.as_deref(), body.avatar_url.as_deref(), body.admin)
        .await?;

    if let Some(admin_status) = body.admin {
        ctx.cache.set(&format!("user:admin:{canonical_user_id}"), admin_status, 3600).await?;
    }

    let request_id = resolve_request_id(&headers);
    record_audit_event(
        &ctx,
        &admin.user_id,
        "admin.user.update",
        "user",
        canonical_user_id,
        request_id,
        json!({
            "displayname": body.displayname,
            "avatar_url": body.avatar_url,
            "admin": body.admin
        }),
    )
    .await?;

    Ok(Json(json!({
        "user_id": canonical_user_id,
        "updated": true
    })))
}
