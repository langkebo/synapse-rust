//! 管理员设备吊销与代登录处理器。

use super::helpers::resolve_user;
use crate::routes::admin::audit::{record_audit_event, resolve_request_id};
use crate::routes::context::AdminContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::AdminUser;
use crate::routes::AppState;
use axum::{extract::State, http::HeaderMap, Extension, Json};
use serde_json::{json, Value};
use synapse_common::types::{DeviceId, UserId};
use synapse_common::ApiError;

/// See [`delete_user_device_admin`].
#[axum::debug_handler(state = AppState)]
pub async fn delete_user_device_admin(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    MatrixPath((user_id, device_id)): MatrixPath<(String, DeviceId)>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = resolve_user(&ctx, &user_id).await?;
    // WEB-15: revoking a super-admin's device (e.g. logging them out / dropping
    // their E2EE identity) must be restricted to a super-admin.
    crate::routes::admin::ensure_super_admin_when_target_is_admin(user.is_admin, &admin)?;
    let rows = ctx.token_auth.revoke_device(&user.user_id, device_id.as_str()).await?;

    if rows == 0 {
        return Err(ApiError::not_found("Device not found".to_string()));
    }
    crate::routes::client_access::clear_device_token_bindings_best_effort(&state, &user.user_id, device_id.as_str())
        .await;

    let request_id = resolve_request_id(&headers);
    if let Err(e) = record_audit_event(
        &ctx,
        &admin.user_id,
        "admin.user.delete_device",
        "device",
        device_id.as_str(),
        request_id,
        json!({
            "admin_role": admin.role,
            "target_user": user.user_id,
            "device_id": device_id.as_str(),
        }),
    )
    .await
    {
        tracing::warn!("Failed to record audit event: {}", e);
    }

    Ok(Json(json!({})))
}

/// See [`delete_user_device_admin_compat`].
#[axum::debug_handler(state = AppState)]
pub async fn delete_user_device_admin_compat(
    admin: AdminUser,
    ctx: State<AdminContext>,
    app_state: State<AppState>,
    path: MatrixPath<(String, DeviceId)>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    delete_user_device_admin(admin, ctx, app_state, path, headers).await
}

/// See [`login_as_user`].
#[axum::debug_handler(state = AppState)]
pub async fn login_as_user(
    admin: AdminUser,
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    client_proof: Option<Extension<synapse_services::client_access::ClientProofContext>>,
    MatrixPath(user_id): MatrixPath<UserId>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = ctx.user_service.get_user_or_not_found(&user_id).await?;

    if user.is_deactivated {
        return Err(ApiError::bad_request("User is deactivated".to_string()));
    }

    let device_id = synapse_common::random_string(10);
    let is_admin = user.is_admin;

    // P0-1 (权限审查 2026-10-05): 禁止普通 admin 互登录其它管理员账户——会签发出含
    // `is_admin` 位的 token，等同获得同级或更高权限。仅 super_admin 可对管理员账户互登录。
    if is_admin {
        crate::routes::admin::ensure_super_admin_for_privilege_change(&admin)?;
    }

    // 在插入 access_tokens 之前必须先在 devices 表中创建对应设备记录，
    // 否则 access_tokens.device_id 上的 fk_access_tokens_device 外键约束会拒绝插入。
    // 见 Admin User Login 500 Internal Error 修复 (2026-09-01)。
    ctx.account_device_list_service
        .create_device(&device_id, &user.user_id, Some("Admin Login Device"))
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create device for admin login", e))?;

    let token = ctx
        .token_auth
        .generate_access_token(&user.user_id, &device_id, is_admin)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to generate token", e))?;

    // 管理员代登录同样属于 Token 签发入口，需绑定到当前设备安装，
    // 否则 app_only 下返回的 access token 无法通过绑定校验。
    crate::routes::client_access::bind_new_session_tokens(
        &state,
        client_proof.as_ref().map(|Extension(context)| context),
        &headers,
        &user.user_id,
        &device_id,
        &[(&token, "access")],
    )
    .await?;

    // A1 (API 路由审计 2026-09-04): 显式记录 admin 互登录事件。中间件那一次记的 actor_id
    // 来自最终生效的 token（即 target user），溯源不到发起的 admin，故单独记一条。
    // `record_audit_event` 内部已 warn-兜底，不会因审计失败阻塞 API 响应。
    let request_id = resolve_request_id(&headers);
    if let Err(e) = record_audit_event(
        &ctx,
        &admin.user_id,
        "admin.login_as_user",
        "user",
        &user.user_id,
        request_id,
        json!({
            "admin_role": admin.role,
            "target_user": user.user_id,
            "target_is_admin": is_admin,
            "device_id": &device_id,
        }),
    )
    .await
    {
        tracing::warn!(
            target: "admin_audit",
            admin_user = %admin.user_id,
            target_user = %user.user_id,
            error = %e,
            "Failed to record login_as_user audit event"
        );
    }

    Ok(Json(json!({
        "access_token": token,
        "device_id": device_id,
        "user_id": user.user_id
    })))
}
