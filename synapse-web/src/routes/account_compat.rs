use super::auth_compat::{
    request_email_verification_with_submit_path, session_client_secret, RequestEmailTokenBody, RequestTokenPurpose,
};
use crate::routes::context::AuthContext;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::UserId;
use crate::routes::extractors::{AuthenticatedUser, MatrixJson, OptionalAuthenticatedUser};
use crate::routes::validate_user_id;
use crate::utils::auth::bearer_token;
use crate::utils::auth::resolve_request_id;
use axum::{
    extract::{Json, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;
use synapse_services::uia_service::UiaService;

/// See [`whoami`].
pub(crate) async fn whoami(State(ctx): State<AuthContext>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    // P-035: Return spec-compliant errcodes for the whoami endpoint.
    // Missing token -> M_MISSING_TOKEN; invalid/expired token -> M_UNKNOWN_TOKEN.
    let token = bearer_token(&headers).map_err(|_| ApiError::missing_token("Missing access token"))?;
    let (user_id, device_id, _is_admin, _is_shadow_banned, is_guest, _appservice_id) =
        ctx.token_auth.validate_token(&token).await.map_err(|e| {
            if e.kind == synapse_common::ApiErrorKind::Internal {
                ApiError::internal_with_cause("Token validation error", e)
            } else {
                ApiError::authentication("Invalid token")
            }
        })?;

    Ok(Json(json!({
        "user_id": user_id,
        "device_id": device_id,
        "is_guest": is_guest
    })))
}

/// See [`can_view_profile_for_requester`].
pub(crate) async fn can_view_profile_for_requester(
    account_identity_service: &synapse_services::account_identity_service::AccountIdentityService,
    requester_id: Option<&str>,
    user_id: &str,
) -> Result<bool, ApiError> {
    let results =
        can_view_profile_for_requester_batch(account_identity_service, requester_id, &[user_id.to_string()]).await?;
    Ok(results.get(user_id).copied().unwrap_or(false))
}

/// See [`can_view_profile_for_requester_batch`].
pub(crate) async fn can_view_profile_for_requester_batch(
    account_identity_service: &synapse_services::account_identity_service::AccountIdentityService,
    requester_id: Option<&str>,
    user_ids: &[String],
) -> Result<std::collections::HashMap<String, bool>, ApiError> {
    account_identity_service.can_view_profile_for_requester_batch(requester_id, user_ids).await
}

/// See [`enforce_profile_visibility`].
pub(crate) async fn enforce_profile_visibility(
    auth_service: &(dyn synapse_services::auth::TokenAuth + Send + Sync),
    account_identity_service: &synapse_services::account_identity_service::AccountIdentityService,
    headers: &HeaderMap,
    user_id: &str,
) -> Result<(), ApiError> {
    let token = bearer_token(headers).ok();
    let requester_id = if let Some(t) = token {
        match auth_service.validate_token(&t).await {
            Ok((id, _, _, _, _, _)) => Some(id),
            Err(e) => {
                // DB/internal errors must propagate (fail-closed); auth failures
                // (expired / invalid / revoked) correctly degrade to anonymous.
                if e.kind == synapse_common::ApiErrorKind::Internal {
                    return Err(ApiError::internal_with_cause("Token validation error", e));
                }
                None
            }
        }
    } else {
        None
    };

    if !can_view_profile_for_requester(account_identity_service, requester_id.as_deref(), user_id).await? {
        return Err(ApiError::forbidden("Profile is private or not visible to you".to_string()));
    }

    Ok(())
}

/// See [`get_profile`].
pub(crate) async fn get_profile(
    State(ctx): State<AuthContext>,
    headers: HeaderMap,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;
    // O-5: Rate limit per-caller for profile reads.
    take_rc_profile_for_caller(&ctx, &headers, &user_id).await?;
    enforce_profile_visibility(ctx.token_auth.as_ref(), &ctx.account_identity_service, &headers, &user_id).await?;

    // Remote user: proxy profile query via federation.
    // Reference: element-hq/synapse `synapse/handlers/profile.py::ProfileHandler.get_profile`
    if let Some(remote_profile) = try_fetch_remote_profile(&ctx, &user_id).await? {
        return Ok(Json(remote_profile));
    }

    Ok(Json(ctx.registration_service.get_profile(&user_id).await?))
}

/// See [`get_displayname`].
pub(crate) async fn get_displayname(
    State(ctx): State<AuthContext>,
    headers: HeaderMap,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;
    // O-5: Rate limit per-caller for profile reads.
    take_rc_profile_for_caller(&ctx, &headers, &user_id).await?;
    enforce_profile_visibility(ctx.token_auth.as_ref(), &ctx.account_identity_service, &headers, &user_id).await?;

    // Remote user: proxy profile query via federation.
    if let Some(remote_profile) = try_fetch_remote_profile(&ctx, &user_id).await? {
        return Ok(Json(single_profile_field(&remote_profile, "displayname")));
    }

    let profile = ctx.registration_service.get_profile(&user_id).await?;

    Ok(Json(single_profile_field(&profile, "displayname")))
}

/// See [`get_avatar_url`].
pub(crate) async fn get_avatar_url(
    State(ctx): State<AuthContext>,
    headers: HeaderMap,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;
    // O-5: Rate limit per-caller for profile reads.
    take_rc_profile_for_caller(&ctx, &headers, &user_id).await?;
    enforce_profile_visibility(ctx.token_auth.as_ref(), &ctx.account_identity_service, &headers, &user_id).await?;

    // Remote user: proxy profile query via federation.
    if let Some(remote_profile) = try_fetch_remote_profile(&ctx, &user_id).await? {
        return Ok(Json(single_profile_field(&remote_profile, "avatar_url")));
    }

    let profile = ctx.registration_service.get_profile(&user_id).await?;

    Ok(Json(single_profile_field(&profile, "avatar_url")))
}

/// Builds a single-field profile response (`{ "<field>": value }`), returning an
/// empty object when the value is unset (`null`, missing, or an empty string).
/// Aligns with upstream Synapse, which omits unset profile fields rather than
/// returning `null`/`""`.
fn single_profile_field(profile: &Value, field: &str) -> Value {
    let mut object = serde_json::Map::new();
    if let Some(value) = profile.get(field).and_then(|value| value.as_str()).filter(|value| !value.is_empty()) {
        object.insert(field.to_string(), Value::String(value.to_string()));
    }
    Value::Object(object)
}

/// If `user_id` belongs to a remote server, fetch its profile via
/// `FederationClient::query_profile`. Returns `Ok(None)` for local users
/// (caller should fall back to the local DB) and `Ok(Some(json))` for
/// successfully fetched remote profiles. Remote fetch failures are
/// propagated as `M_NOT_FOUND` so clients see a consistent error shape.
async fn try_fetch_remote_profile(ctx: &AuthContext, user_id: &str) -> Result<Option<Value>, ApiError> {
    let local_server = ctx.server_name.as_str();
    let server_name = match user_id.rsplit_once(':') {
        Some((_, srv)) if srv != local_server => srv,
        _ => return Ok(None),
    };

    let federation_client = ctx.federation_client.clone();
    let profile = federation_client.query_profile(server_name, user_id).await.map_err(|e| {
        tracing::warn!(user_id = %user_id, server = %server_name, error = %e, "Federation query_profile failed");
        ApiError::not_found("Profile not found on remote server".to_string())
    })?;

    let mut profile_json = serde_json::Map::new();
    profile_json.insert("user_id".to_string(), Value::String(user_id.to_string()));
    if let Some(displayname) = profile.displayname.as_deref().filter(|value| !value.is_empty()) {
        profile_json.insert("displayname".to_string(), Value::String(displayname.to_string()));
    }
    if let Some(avatar_url) = profile.avatar_url.as_deref().filter(|value| !value.is_empty()) {
        profile_json.insert("avatar_url".to_string(), Value::String(avatar_url.to_string()));
    }

    Ok(Some(Value::Object(profile_json)))
}

/// Request body for [`update_displayname`].
#[derive(Debug, Deserialize)]
pub struct UpdateDisplaynameBody {
    pub displayname: Option<String>,
}

/// See [`update_displayname`].
pub(crate) async fn update_displayname(
    State(ctx): State<AuthContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(user_id): MatrixPath<UserId>,
    MatrixJson(body): MatrixJson<UpdateDisplaynameBody>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;
    let user_id = user_id.as_str();

    // O-5: Rate limit per-caller for profile writes (authenticated caller).
    take_rc_profile_token(&ctx.cache, &auth_user.user_id, &ctx.config.rate_limit.rc_profile).await?;

    let displayname =
        body.displayname.as_deref().ok_or_else(|| ApiError::bad_request("Displayname required".to_string()))?;

    if displayname.len() > 255 {
        return Err(ApiError::bad_request("Displayname too long (max 255 characters)".to_string()));
    }

    if user_id != auth_user.user_id {
        return Err(ApiError::forbidden("Access denied".to_string()));
    }

    ctx.account_identity_service.ensure_active_user_exists(user_id).await?;

    ctx.registration_service.update_user_profile(user_id, Some(displayname), None).await?;
    Ok(Json(json!({})))
}

/// Request body for [`update_avatar`].
#[derive(Debug, Deserialize)]
pub struct UpdateAvatarBody {
    pub avatar_url: Option<String>,
}

/// See [`update_avatar`].
pub(crate) async fn update_avatar(
    State(ctx): State<AuthContext>,
    auth_user: AuthenticatedUser,
    MatrixPath(user_id): MatrixPath<UserId>,
    MatrixJson(body): MatrixJson<UpdateAvatarBody>,
) -> Result<Json<Value>, ApiError> {
    validate_user_id(&user_id)?;
    let user_id = user_id.as_str();

    // O-5: Rate limit per-caller for profile writes.
    take_rc_profile_token(&ctx.cache, &auth_user.user_id, &ctx.config.rate_limit.rc_profile).await?;

    let avatar_url =
        body.avatar_url.as_deref().ok_or_else(|| ApiError::bad_request("Avatar URL required".to_string()))?;

    if avatar_url.len() > 255 {
        return Err(ApiError::bad_request("Avatar URL too long (max 255 characters)".to_string()));
    }

    if user_id != auth_user.user_id {
        return Err(ApiError::forbidden("Access denied".to_string()));
    }

    ctx.account_identity_service.ensure_active_user_exists(user_id).await?;

    ctx.registration_service.update_user_profile(user_id, None, Some(avatar_url)).await?;
    Ok(Json(json!({})))
}

/// Apply the `rc_profile` token bucket to a profile handler, keyed by the
/// authenticated caller (or the path user when anonymous).
///
/// The path-based middleware cannot express `/_matrix/client/v3/profile/{user_id}`,
/// so the limit is enforced here. Upstream #20172 applies `rc_profile` to
/// profile modification endpoints.
async fn take_rc_profile_for_caller(
    ctx: &AuthContext,
    headers: &HeaderMap,
    path_user_id: &str,
) -> Result<(), ApiError> {
    // Resolve the caller: authenticated user_id, or fall back to the path
    // user_id (for GET /profile/{user_id} without auth).
    let caller = match bearer_token(headers).ok() {
        Some(token) => ctx.token_auth.validate_token(&token).await.ok().map(|(id, _, _, _, _, _)| id),
        None => None,
    };
    let key_user = caller.as_deref().unwrap_or(path_user_id);
    let rule = &ctx.config.rate_limit.rc_profile;
    let key = format!("ratelimit:rc_profile:{key_user}");
    let decision = ctx.cache.rate_limit_token_bucket_take(&key, rule.per_second, rule.burst_size).await?;
    if !decision.allowed {
        return Err(ApiError::rate_limited_with_retry(decision.retry_after_seconds.saturating_mul(1000)));
    }
    Ok(())
}

/// Direct token-bucket take for authenticated callers (write endpoints).
async fn take_rc_profile_token(
    cache: &synapse_cache::CacheManager,
    user_id: &str,
    rule: &synapse_common::rate_limit_config::RateLimitRule,
) -> Result<(), ApiError> {
    let key = format!("ratelimit:rc_profile:{user_id}");
    let decision = cache.rate_limit_token_bucket_take(&key, rule.per_second, rule.burst_size).await?;
    if !decision.allowed {
        return Err(ApiError::rate_limited_with_retry(decision.retry_after_seconds.saturating_mul(1000)));
    }
    Ok(())
}

/// Request body for [`change_password_uia`].
///
/// `auth` stays `Value`: UIA stages are an open protocol (`m.login.*` with
/// per-stage payloads), so only the envelope is addressable here.
///
/// `logout_devices` is a **top-level** body field per the spec (bool, default
/// `true`); it is not part of the `auth` envelope.
#[derive(Debug, Deserialize)]
pub(crate) struct ChangePasswordBody {
    #[serde(default)]
    new_password: Option<String>,
    #[serde(default)]
    auth: Option<Value>,
    #[serde(default)]
    logout_devices: Option<bool>,
}

/// See [`change_password_uia`].
pub(crate) async fn change_password_uia(
    State(ctx): State<AuthContext>,
    headers: HeaderMap,
    auth_user: OptionalAuthenticatedUser,
    MatrixJson(body): MatrixJson<ChangePasswordBody>,
) -> Result<axum::response::Response, ApiError> {
    let request_id = resolve_request_id(&headers);
    let new_password =
        body.new_password.as_deref().ok_or_else(|| ApiError::bad_request("New password required".to_string()))?;

    let auth = body.auth.unwrap_or_else(|| serde_json::json!({}));
    let auth_type = auth.get("type").and_then(|v| v.as_str()).unwrap_or("");

    if auth_type.is_empty() {
        let user_id =
            auth_user.user_id.as_deref().ok_or_else(|| ApiError::missing_token("Access token required".to_string()))?;
        let session = ctx.uia_service.create_session(user_id, UiaService::get_password_change_flows()).await;
        return Ok((
            StatusCode::UNAUTHORIZED,
            Json(ctx.uia_service.build_uia_response(
                &session,
                "M_UIA_REQUIRED",
                "User-Interactive Authentication required",
            )),
        )
            .into_response());
    }

    match auth_type {
        "m.login.password" => {
            let password = auth
                .get("password")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::bad_request("Password required for m.login.password".to_string()))?;

            let user_identifier = auth
                .get("identifier")
                .and_then(|i| i.get("user"))
                .and_then(|u| u.as_str())
                .or_else(|| auth.get("user").and_then(|u| u.as_str()))
                .or_else(|| auth.get("user_id").and_then(|u| u.as_str()));

            let authenticated_user_id = auth_user
                .user_id
                .as_deref()
                .ok_or_else(|| ApiError::missing_token("Access token required for m.login.password".to_string()))?;

            // Per Matrix spec, if identifier/user/user_id is not provided,
            // the authenticated user is implied.
            let resolved_user_id = if let Some(username) = user_identifier {
                if username.starts_with('@') {
                    username.to_string()
                } else {
                    format!("@{}:{}", username, ctx.server_name)
                }
            } else {
                authenticated_user_id.to_string()
            };

            if resolved_user_id != authenticated_user_id {
                return Err(ApiError::forbidden("User mismatch".to_string()));
            }

            // MSC4204 / Matrix v1.3: `logout_devices` is a top-level body field
            // (not part of `auth`) defaulting to true (revoke all sessions).
            // Clients set it to false to keep their current session alive.
            let logout_devices = body.logout_devices.unwrap_or(true);

            ctx.registration_service
                .change_password(
                    authenticated_user_id,
                    Some(password),
                    new_password,
                    auth_user.device_id.as_deref(),
                    logout_devices,
                )
                .await?;

            Ok(Json(json!({})).into_response())
        }
        "m.login.email.identity" => {
            let threepid_creds = auth.get("threepid_creds").unwrap_or(&auth);
            let sid = threepid_creds
                .get("sid")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::bad_request("Session ID (sid) is required".to_string()))?;
            let client_secret = threepid_creds
                .get("client_secret")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::bad_request("Client secret is required".to_string()))?;

            let sid_int: i64 =
                sid.parse().map_err(|_| ApiError::bad_request("Invalid session ID format".to_string()))?;

            // Email-based reset honours the top-level `logout_devices` too
            // (spec default true). A device may only be preserved when the
            // caller is authenticated as the reset target itself — otherwise a
            // foreign token could keep a session alive.
            let logout_devices = body.logout_devices.unwrap_or(true);
            let device_for = |target: &str| -> Option<&str> {
                if auth_user.user_id.as_deref() == Some(target) {
                    auth_user.device_id.as_deref()
                } else {
                    None
                }
            };

            // Pre-flight: `claim_used_token` below physically deletes the
            // session row, so an unsatisfiable `logout_devices: false` must be
            // rejected *before* consuming it — otherwise the client would need
            // to repeat `requestToken` just to retry with `true`.
            if !logout_devices {
                let peek = ctx
                    .email_verification_service
                    .get_verification_token_by_id(sid_int)
                    .await
                    .map_err(|e| {
                        tracing::error!(
                            request_id = %request_id,
                            sid = sid_int,
                            error = %e,
                            "Failed to load verification token"
                        );
                        e
                    })?
                    .filter(|t| {
                        t.is_used && t.expires_at.is_some_and(|expires_at| expires_at > current_timestamp_millis())
                    })
                    .ok_or_else(|| {
                        ApiError::bad_request(
                            "Verification session is invalid, expired, or has not been submitted".to_string(),
                        )
                    })?;
                let target_user_id = peek.user_id.ok_or_else(|| {
                    ApiError::bad_request("Verification session is not valid for password reset".to_string())
                })?;
                if device_for(&target_user_id).is_none() {
                    return Err(ApiError::bad_request(
                        "logout_devices=false requires an access token with a device ID".to_string(),
                    ));
                }
            }

            let verification_token = ctx
                .email_verification_service
                .claim_used_token(sid_int)
                .await
                .map_err(|e| {
                    tracing::error!(
                        request_id = %request_id,
                        sid = sid_int,
                        error = %e,
                        "Failed to claim verification token"
                    );
                    // WEB-24: the internal step name stays in the server log; the
                    // client only sees the generic database error.
                    ApiError::database("Database error".to_string())
                })?
                .ok_or_else(|| {
                    ApiError::bad_request(
                        "Verification session is invalid, expired, or has not been submitted".to_string(),
                    )
                })?;

            if session_client_secret(verification_token.session_data.as_ref()) != Some(client_secret) {
                ::tracing::warn!(
                    target: "security_audit",
                    request_id = %request_id,
                    event = "password_reset_client_secret_mismatch",
                    sid = sid_int,
                    "client_secret mismatch on consumed verification token"
                );
                return Err(ApiError::bad_request("Client secret mismatch".to_string()));
            }

            let user_id = verification_token.user_id.ok_or_else(|| {
                ApiError::bad_request("Verification session is not valid for password reset".to_string())
            })?;

            // Email-based reset honours the top-level `logout_devices` too
            // (spec default true). A device may only be preserved when the
            // caller is authenticated as the reset target itself — otherwise a
            // foreign token could keep a session alive. The pre-flight above
            // already rejects this case before the session is consumed; the
            // `None` here is only a backstop for the service-side check.
            let current_device_id = device_for(&user_id);
            ctx.registration_service
                .change_password(&user_id, None, new_password, current_device_id, logout_devices)
                .await?;

            Ok(Json(json!({})).into_response())
        }
        _ => {
            let user_id = auth_user
                .user_id
                .as_deref()
                .ok_or_else(|| ApiError::missing_token("Access token required".to_string()))?;
            let session = ctx.uia_service.create_session(user_id, UiaService::get_password_change_flows()).await;
            Ok((
                StatusCode::UNAUTHORIZED,
                Json(ctx.uia_service.build_uia_response(
                    &session,
                    "M_UIA_REQUIRED",
                    "m.login.password authentication required",
                )),
            )
                .into_response())
        }
    }
}

/// See [`request_password_email_verification`].
pub(crate) async fn request_password_email_verification(
    State(ctx): State<AuthContext>,
    headers: HeaderMap,
    MatrixJson(body): MatrixJson<RequestEmailTokenBody>,
) -> Result<Json<Value>, ApiError> {
    let request_id = resolve_request_id(&headers);

    // 不向客户端暴露"邮箱是否注册"。`RequestTokenPurpose::PasswordReset` 交给
    // 共享实现去判定：仍创建一个验证会话（客户端拿到真实 `sid`，响应与命中
    // 账户时逐字节一致），但会话不绑定任何用户 —— 下游 `change_password_uia`
    // 在 m.login.email.identity 分支显式拒绝 user_id 为空的 session，所以占位
    // 会话无法重置任何账户的密码。切断 OWASP A07 类账户枚举通道。
    // 开关见 `synapse-common/src/config/server.rs::request_token_inhibit_3pid_errors`。
    request_email_verification_with_submit_path(
        &ctx,
        &body,
        "/_matrix/client/v3/account/password/email/submitToken",
        None,
        RequestTokenPurpose::PasswordReset,
        &request_id,
    )
    .await
}

/// Request body for [`deactivate_account`].
///
/// Only the UIA envelope is addressable; `auth` stages stay `Value` (open
/// protocol, same rationale as [`ChangePasswordBody`]).
///
/// `erase` (spec v1.10) requests best-effort erasure of the user's content. This
/// server does not implement content erasure, so `erase: true` is rejected with
/// 501 rather than silently deactivating without erasing.
#[derive(Debug, Deserialize)]
pub(crate) struct DeactivateAccountBody {
    #[serde(default)]
    auth: Option<Value>,
    #[serde(default)]
    erase: Option<bool>,
}

/// `erase: true` 的拒绝语义（ARCH-03 语义表：**端点可用、请求字段被拒** ⇒ 501 + `M_UNKNOWN`）。
///
/// 为什么是 501 而不是 404：`/account/deactivate` 这个端点是提供了的，只有 `erase` 这个
/// 字段/操作没实现；404 `M_UNRECOGNIZED` 表示"端点不存在"，会误导客户端去换端点。
/// 为什么必须在任何副作用之前返回：接受 `erase: true` 却只做"不擦除的停用"，等于对一条
/// 从未执行的指令回了 success。
///
/// 这条 message 刻意带上文档路径：客户端作者拿到 501 时要知道"能做什么、不能做什么"，
/// 而不是去猜是不是服务端坏了（`.trae/rules/project_rules.md` 里 MSC3245 那类
/// "能力台账与实现不符"的坑，就是靠 message 指路才不再复发）。
fn reject_unsupported_account_erasure() -> ApiError {
    ApiError::not_supported(
        "erase=true is not supported by this server (account deactivation without erasure is; \
         see docs/synapse-rust/API_COVERAGE_REPORT.md §6.5); the account was not deactivated"
            .to_string(),
    )
}

/// See [`deactivate_account`].
pub(crate) async fn deactivate_account(
    State(ctx): State<AuthContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<DeactivateAccountBody>,
) -> Result<axum::response::Response, ApiError> {
    let auth = body.auth.as_ref();
    if let Err(uia_response) = ctx
        .account_identity_service
        .require_deactivate_account_uia(
            &ctx.uia_service,
            auth,
            &auth_user.user_id,
            &ctx.token_auth,
            &ctx.credential_auth,
        )
        .await
    {
        return Ok((StatusCode::UNAUTHORIZED, Json(uia_response)).into_response());
    }

    // Checked before any side effect (rationale: `reject_unsupported_account_erasure`).
    if body.erase == Some(true) {
        return Err(reject_unsupported_account_erasure());
    }

    let user_id = auth_user.user_id.clone();

    // The full deactivation pipeline: cancel MSC4140 delayed events → part from
    // every room → delete pushers → revoke tokens/devices. This used to call the
    // bare identity teardown, which left scheduled messages able to fire, the
    // user still joined to their rooms, and pushers alive.
    ctx.account_deactivation_service.deactivate(&user_id).await?;

    ctx.cache.delete(&format!("user:active:{user_id}")).await;

    ctx.cache.delete(&format!("token:{}", auth_user.access_token)).await;

    Ok(Json(json!({
        "id_server_unbind_result": "success"
    }))
    .into_response())
}

/// See [`get_threepids`].
pub(crate) async fn get_threepids(
    State(ctx): State<AuthContext>,
    auth_user: AuthenticatedUser,
) -> Result<Json<Value>, ApiError> {
    let user_id = &auth_user.user_id;

    let threepids = ctx.account_identity_service.get_user_threepids(user_id).await?;

    let threepids_list: Vec<Value> = threepids
        .iter()
        .map(|t| {
            json!({
                "medium": t.medium,
                "address": t.address,
                "validated_ts": t.validated_at.unwrap_or(0),
                "added_at": t.added_ts
            })
        })
        .collect();

    Ok(Json(json!({
        "threepids": threepids_list
    })))
}

/// Request body for [`add_threepid`] (`/account/3pid`,
/// `/account/3pid/add`, `/account/3pid/bind`).
///
/// The `is_*` fields carry the *identity-server* session credentials, which are
/// deliberately separate from the homeserver `sid` / `client_secret`.
///
/// `auth` is the UIA envelope (`m.login.*` stages stay `Value`, same rationale
/// as [`ChangePasswordBody`]); all three mounts require it.
#[derive(Debug, Deserialize)]
pub(crate) struct AddThreepidBody {
    #[serde(default)]
    auth: Option<Value>,
    #[serde(default)]
    sid: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    id_server: Option<String>,
    #[serde(default)]
    is_sid: Option<String>,
    #[serde(default)]
    id_access_token: Option<String>,
    #[serde(default)]
    is_client_secret: Option<String>,
}

/// See [`add_threepid`].
pub(crate) async fn add_threepid(
    State(ctx): State<AuthContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<AddThreepidBody>,
) -> Result<axum::response::Response, ApiError> {
    let request_id = resolve_request_id(&headers);
    let user_id = &auth_user.user_id;
    let now = current_timestamp_millis();

    // Spec: `/account/3pid`, `/account/3pid/add` and `/account/3pid/bind` all
    // use User-Interactive Authentication. The `sid` only proves control of the
    // address, so without UIA a stolen access token alone could attach a 3PID.
    // Gated before the sid is claimed: a failed UIA attempt must not burn the
    // verification session.
    if let Err(uia_response) = ctx
        .account_identity_service
        .require_add_threepid_uia(&ctx.uia_service, body.auth.as_ref(), user_id, &ctx.token_auth, &ctx.credential_auth)
        .await
    {
        return Ok((StatusCode::UNAUTHORIZED, Json(uia_response)).into_response());
    }

    let sid = body.sid.as_deref().ok_or_else(|| ApiError::bad_request("Session ID (sid) is required".to_string()))?;
    let client_secret =
        body.client_secret.as_deref().ok_or_else(|| ApiError::bad_request("Client secret is required".to_string()))?;

    let sid_int: i64 = sid.parse().map_err(|_| ApiError::bad_request("Invalid session ID format".to_string()))?;

    // 原子消费已校验会话：DELETE ... RETURNING 在单条 SQL 中完成"取出 + 删除",
    // 任何后续校验失败时 token 都已物理销毁，不能被重放。
    let verification_token = ctx
        .email_verification_service
        .claim_used_token(sid_int)
        .await
        .map_err(|e| {
            tracing::error!(
                request_id = %request_id,
                sid = sid_int,
                user_id = %user_id,
                error = %e,
                "Failed to claim verification token"
            );
            // WEB-24: internal step name only in the log, not in the response.
            ApiError::database("Database error".to_string())
        })?
        .ok_or_else(|| {
            ApiError::bad_request("Verification session is invalid, expired, or has not been submitted".to_string())
        })?;

    if session_client_secret(verification_token.session_data.as_ref()) != Some(client_secret) {
        ::tracing::warn!(
            target: "security_audit",
            event = "threepid_add_client_secret_mismatch",
            sid = sid_int,
            user_id = user_id.as_str(),
            "client_secret mismatch on consumed verification token"
        );
        return Err(ApiError::bad_request("Client secret mismatch".to_string()));
    }

    let session_purpose =
        verification_token.session_data.as_ref().and_then(|d| d.get("purpose")).and_then(|v| v.as_str());
    if session_purpose != Some("3pid_add") {
        ::tracing::warn!(
            target: "security_audit",
            event = "threepid_add_session_purpose_mismatch",
            sid = sid_int,
            user_id = user_id.as_str(),
            purpose = session_purpose,
            "Verification session was not requested for 3PID add"
        );
        return Err(ApiError::bad_request("Verification session is not valid for adding a 3PID".to_string()));
    }

    let session_user = verification_token
        .user_id
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("Verification session is not bound to a user".to_string()))?;
    if session_user != user_id {
        ::tracing::warn!(
            target: "security_audit",
            event = "threepid_add_user_mismatch",
            sid = sid_int,
            authenticated_user = user_id.as_str(),
            session_user = session_user,
            "Verification session belongs to a different user"
        );
        return Err(ApiError::forbidden("Verification session belongs to a different user".to_string()));
    }

    let medium = "email";
    let address = verification_token.email.as_str();

    let rows_affected =
        ctx.account_identity_service.add_verified_threepid(user_id, medium, address, now, now).await.map_err(|e| {
            tracing::error!(
                request_id = %request_id,
                user_id = %user_id,
                medium = %medium,
                address = %address,
                error = %e,
                "Failed to add threepid"
            );
            // WEB-24: internal step name only in the log, not in the response.
            ApiError::database("Database error".to_string())
        })?;

    if rows_affected == 0 {
        ::tracing::warn!(
            target: "security_audit",
            event = "threepid_add_address_already_bound",
            user_id = user_id.as_str(),
            medium = medium,
            "3PID address is already bound to a different account"
        );
        return Err(ApiError::threepid_in_use("This 3PID is already bound to a different account".to_string()));
    }

    // 仅在本地校验通过后，才可选地把 3PID 推到身份服务器。这里使用与本地校验
    // 解耦的独立 IS 会话凭证 (is_sid / is_client_secret)，避免误把 HS 的 sid
    // 当成 IS 的 sid 来用。
    let id_server = body.id_server.as_deref();
    let is_sid = body.is_sid.as_deref();
    let id_access_token = body.id_access_token.as_deref();
    let is_client_secret = body.is_client_secret.as_deref();
    if let (Some(id_server), Some(is_sid), Some(id_access_token), Some(is_client_secret)) =
        (id_server, is_sid, id_access_token, is_client_secret)
    {
        if let Err(e) =
            ctx.identity_service.bind_three_pid(id_server, id_access_token, is_sid, is_client_secret, user_id).await
        {
            ::tracing::warn!(
                request_id = %request_id,
                user_id = %user_id,
                medium = %medium,
                address = %address,
                id_server = %id_server,
                error = %e,
                "Failed to bind 3PID via Identity Server"
            );
        }
    }

    Ok(Json(json!({})).into_response())
}

/// See [`request_3pid_add_email_verification`].
pub(crate) async fn request_3pid_add_email_verification(
    State(ctx): State<AuthContext>,
    headers: HeaderMap,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<RequestEmailTokenBody>,
) -> Result<Json<Value>, ApiError> {
    let request_id = resolve_request_id(&headers);
    request_email_verification_with_submit_path(
        &ctx,
        &body,
        "/_matrix/client/v3/account/3pid/email/submitToken",
        Some(auth_user.user_id.as_str()),
        RequestTokenPurpose::ThreePidAdd,
        &request_id,
    )
    .await
}

/// The `DeleteThreepidRequest` struct.
#[derive(Debug, Deserialize)]
pub(crate) struct DeleteThreepidRequest {
    medium: String,
    address: String,
    /// Identity server to unbind from (required for `unbind`, ignored by `delete`).
    #[serde(default)]
    id_server: Option<String>,
    /// Access token for the identity server (required for `unbind`, ignored by `delete`).
    #[serde(default)]
    id_access_token: Option<String>,
}

/// See [`delete_threepid`].
pub(crate) async fn delete_threepid(
    State(ctx): State<AuthContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<DeleteThreepidRequest>,
) -> Result<Json<Value>, ApiError> {
    let user_id = &auth_user.user_id;

    ctx.account_identity_service.remove_threepid(user_id, &body.medium, &body.address).await?;

    Ok(Json(json!({})))
}

/// See [`unbind_threepid`].
pub(crate) async fn unbind_threepid(
    State(ctx): State<AuthContext>,
    auth_user: AuthenticatedUser,
    MatrixJson(body): MatrixJson<DeleteThreepidRequest>,
) -> Result<Json<Value>, ApiError> {
    let user_id = &auth_user.user_id;

    // If id_server and id_access_token are provided, unbind from the remote
    // identity server first. Local removal proceeds regardless of remote
    // outcome to avoid leaking stale local bindings.
    if let (Some(id_server), Some(id_access_token)) = (&body.id_server, &body.id_access_token) {
        if let Err(e) =
            ctx.identity_service.unbind_three_pid(id_server, id_access_token, &body.address, &body.medium).await
        {
            tracing::warn!(
                id_server = %id_server,
                medium = %body.medium,
                error = %e,
                "Failed to unbind 3PID from remote identity server; proceeding with local removal"
            );
        }
    }

    ctx.account_identity_service.remove_threepid(user_id, &body.medium, &body.address).await?;

    Ok(Json(json!({})))
}

// ============================================================================
// O-5: Profile rate limiting (rc_profile) — tests
// ============================================================================
#[cfg(test)]
mod single_profile_field_tests {
    use super::single_profile_field;
    use serde_json::json;

    /// The V-8 contract: `GET /profile/{userId}/{field}` omits an unset field
    /// entirely (`{}`) instead of materialising `null`/`""`.
    ///
    /// This is the coverage the external `account_compat_route_tests` claimed but
    /// did not have: those cases asserted on a hand-built `json!({})` literal
    /// rather than on this function, so they would have stayed green with the
    /// behaviour reverted.
    #[test]
    fn unset_fields_are_omitted_never_materialised() {
        // Set value → `{ "<field>": value }`.
        assert_eq!(
            single_profile_field(&json!({"displayname": "Alice"}), "displayname"),
            json!({"displayname": "Alice"})
        );

        // Empty string counts as unset (upstream omits it).
        assert_eq!(single_profile_field(&json!({"displayname": ""}), "displayname"), json!({}));

        // Explicit null counts as unset.
        assert_eq!(single_profile_field(&json!({"displayname": null}), "displayname"), json!({}));

        // Absent key counts as unset.
        assert_eq!(single_profile_field(&json!({"avatar_url": "mxc://x/y"}), "displayname"), json!({}));

        // A non-string value cannot be a profile field, so it is dropped rather
        // than echoed as a wrong-typed field.
        assert_eq!(single_profile_field(&json!({"displayname": 42}), "displayname"), json!({}));

        // Only the requested field is projected, never the whole profile.
        assert_eq!(
            single_profile_field(&json!({"displayname": "Alice", "avatar_url": "mxc://x/y"}), "avatar_url"),
            json!({"avatar_url": "mxc://x/y"})
        );
    }
}

#[cfg(test)]
mod rc_profile_limit_tests {
    use super::take_rc_profile_token;
    use synapse_cache::{CacheConfig, CacheManager};
    use synapse_common::RateLimitRule;

    fn cache() -> CacheManager {
        CacheManager::new(&CacheConfig::default())
    }

    #[tokio::test]
    async fn rc_profile_bucket_blocks_after_burst() {
        let cache = cache();
        let rule = RateLimitRule { per_second: 1, burst_size: 1 };
        assert!(take_rc_profile_token(&cache, "@alice:example.com", &rule).await.is_ok(), "首个请求应放行");
        let second = take_rc_profile_token(&cache, "@alice:example.com", &rule).await;
        let err = second.expect_err("突发额度用尽后必须限流");
        assert!(err.is_rate_limited(), "必须是 429 M_LIMIT_EXCEEDED，实际：{err}");
    }

    #[tokio::test]
    async fn rc_profile_bucket_is_per_user() {
        let cache = cache();
        let rule = RateLimitRule { per_second: 1, burst_size: 1 };
        assert!(take_rc_profile_token(&cache, "@alice:example.com", &rule).await.is_ok());
        assert!(
            take_rc_profile_token(&cache, "@bob:example.com", &rule).await.is_ok(),
            "限流桶必须按用户隔离，否则一个用户可耗尽他人的 profile 额度"
        );
    }

    #[test]
    fn rc_profile_config_key_exists() {
        // Guard: ensure the `rc_profile` key is present in RateLimitConfig.
        // If this test fails after a refactor, the default rate limit for
        // profile endpoints has been lost.
        let config = synapse_common::config::RateLimitConfig::default();
        assert_eq!(config.rc_profile.per_second, 1, "rc_profile.per_second 默认值必须为 1");
        assert_eq!(config.rc_profile.burst_size, 5, "rc_profile.burst_size 默认值必须为 5");
    }
}

// ============================================================================
// B-4: spec body fields that were read from the wrong place / not declared
// ============================================================================
#[cfg(test)]
mod spec_body_field_tests {
    use super::{reject_unsupported_account_erasure, ChangePasswordBody, DeactivateAccountBody};

    /// `logout_devices` is a top-level body field, defaulting to true.
    #[test]
    fn change_password_reads_top_level_logout_devices() {
        let body: ChangePasswordBody =
            serde_json::from_value(serde_json::json!({"new_password": "pw", "logout_devices": false}))
                .expect("logout_devices must be accepted at the top level");
        assert_eq!(body.logout_devices, Some(false), "顶层 logout_devices=false 必须被读到");

        let defaulted: ChangePasswordBody = serde_json::from_value(serde_json::json!({"new_password": "pw"})).unwrap();
        assert_eq!(defaulted.logout_devices, None, "缺省时交给调用点按规范默认 true");

        // A copy inside the `auth` envelope is not the spec location and must not
        // be mistaken for the top-level field.
        let nested: ChangePasswordBody = serde_json::from_value(serde_json::json!({
            "new_password": "pw",
            "auth": {"type": "m.login.password", "logout_devices": false}
        }))
        .unwrap();
        assert_eq!(nested.logout_devices, None, "auth 内部的 logout_devices 不是规范字段位置");
    }

    /// `erase` is declared so `erase: true` can be rejected instead of ignored.
    #[test]
    fn deactivate_declares_erase() {
        let body: DeactivateAccountBody =
            serde_json::from_value(serde_json::json!({"erase": true})).expect("erase must be accepted");
        assert_eq!(body.erase, Some(true));

        let defaulted: DeactivateAccountBody = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(defaulted.erase, None);

        let off: DeactivateAccountBody = serde_json::from_value(serde_json::json!({"erase": false})).unwrap();
        assert_eq!(off.erase, Some(false), "erase=false 仍按常规停用流程处理");
    }

    /// ARCH-03 语义表：**端点可用、请求字段被拒** ⇒ 501 + `M_UNKNOWN`（不是 404）。
    ///
    /// 变异：把 `reject_unsupported_account_erasure` 换成 `not_implemented`（404）⇒ 红。
    #[test]
    fn erase_true_pins_501_m_unknown() {
        let err = reject_unsupported_account_erasure();
        assert_eq!(
            err.code.as_str(),
            "M_UNKNOWN",
            "erase 是字段级不支持，必须用 M_UNKNOWN，不能复用「端点不存在」的 M_UNRECOGNIZED"
        );
        assert_eq!(
            err.http_status(),
            axum::http::StatusCode::NOT_IMPLEMENTED,
            "端点本身可用 ⇒ 501；404 会让客户端以为 /account/deactivate 不存在"
        );
        assert!(err.message.contains("erase=true is not supported"));
        assert!(err.message.contains("API_COVERAGE_REPORT.md"), "message 要指路，别让客户端猜");
    }
}
