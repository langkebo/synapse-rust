//! Compatibility surface for the client-server auth endpoints.
//!
//! Handlers are grouped by endpoint family:
//! - this module: registration (`/register`, `/register/available`)
//! - [`login`]: login / logout / refresh / QR token flows
//! - [`tokens`]: email `requestToken` / `submitToken`
//! - [`fallback_pages`]: the spec HTML fallback pages

use crate::routes::client_access::bind_new_session_tokens;
use crate::routes::context::AuthContext;
use crate::routes::extractors::MatrixJson;
use crate::routes::extractors::{MatrixQuery, OptionalAuthenticatedUser};
use crate::routes::AppState;
use crate::utils::ip::{effective_client_ip, PeerAddr};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::ApiError;
use synapse_services::auth_capabilities;
use synapse_services::captcha_service::VerifyCaptchaRequest;
use synapse_services::client_access::ClientProofContext;

mod fallback_pages;
mod login;
mod register_context;
mod tokens;

use register_context::RegisterContext;

pub(crate) use fallback_pages::*;
pub(crate) use login::*;
pub(crate) use tokens::*;

#[derive(Debug, Default, Deserialize)]
pub(crate) struct RegisterQuery {
    pub(crate) kind: Option<String>,
}

/// See [`register`].
pub(crate) async fn register(
    State(ctx): State<RegisterContext>,
    State(state): State<AppState>,
    client_proof: Option<Extension<ClientProofContext>>,
    peer: PeerAddr,
    headers: HeaderMap,
    MatrixQuery(query): MatrixQuery<RegisterQuery>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Response, ApiError> {
    let client_proof = client_proof.map(|Extension(context)| context);
    let is_guest = query.kind.as_deref() == Some("guest") || body.get("kind").and_then(|v| v.as_str()) == Some("guest");

    if is_guest {
        if !ctx.config.server.enable_registration {
            return Err(ApiError::forbidden("Registration is disabled".to_string()));
        }
        // D-10: `POST /register?kind=guest` takes the same optional device
        // fields as `POST /register/guest`; passing them through keeps a
        // client's pre-allocated E2EE device id intact.
        let guest_device_id = body.get("device_id").and_then(|v| v.as_str());
        let guest_display_name = body.get("initial_device_display_name").and_then(|v| v.as_str());
        let (user, device_id, access_token) =
            ctx.credential_auth.register_guest_account(guest_device_id, guest_display_name).await?;

        bind_new_session_tokens(
            &state,
            client_proof.as_ref(),
            &headers,
            &user.user_id,
            &device_id,
            &[(&access_token, "access")],
        )
        .await?;

        return Ok(Json(json!({
            "access_token": access_token,
            "device_id": device_id,
            "user_id": user.user_id,
            "is_guest": true,
            "expires_in": ctx.token_auth.token_expiry(),
            "well_known": {
                "m.homeserver": {
                    "base_url": ctx.config.server.get_public_baseurl()
                }
            }
        }))
        .into_response());
    }

    // MSC4190：应用服务注册虚拟用户。
    //
    // 判据同上游 —— **看 token，不看 body 里的 type**：AS 用它的 as_token 调
    // `POST /register`，服务器认出这是 AS 就按 AS 语义处理。用 body 判会挡住
    // 按上游写法实现的 bridge（它们不带 `type`）。
    if let Some(service) = appservice_for_register(&ctx, &headers).await? {
        return register_appservice_user(&ctx, &service, &body).await;
    }

    // 审计 #9：上游 `password_config.enabled = false` 禁用本地密码注册/登录。
    if !ctx.config.password_config.enabled {
        return Err(ApiError::forbidden("Password registration is disabled on this server".to_string()));
    }

    let username = body.get("username").and_then(|v| v.as_str());
    let password = body.get("password").and_then(|v| v.as_str());

    // P-038: When the `auth` field is absent the request has not completed any
    // UIA stage. Matrix spec requires returning HTTP 401 with the available
    // flows so the client can start the User-Interactive Authentication flow.
    // Returning 200 makes Element interpret the body as a successful
    // registration and crash reading a missing user_id.
    let Some(auth) = body.get("auth") else {
        return Ok(registration_uia_challenge(
            &ctx.config,
            "M_UIA_REQUIRED",
            "User-Interactive Authentication required",
        ));
    };

    // WEB-05：门禁在此真正生效 —— `m.login.registration_token` 会校验并消费
    // 注册 token，`enable_registration_captcha` 开启时强制 `captcha_id` + `code`。
    // 不校验任何凭证的 `m.login.password` 阶段已从广播的 flow 中移除。
    let proof = match verify_registration_auth(&ctx, auth).await {
        Ok(proof) => proof,
        Err(challenge) => return Ok(*challenge),
    };

    // Auth field is present. Password is always required for non-guest
    // registration. A missing password at this point is a client error.
    let password = password.ok_or_else(|| ApiError::bad_request("Password required".to_string()))?;

    // P-037: Matrix spec allows servers to auto-generate a localpart when the
    // `username` field is omitted. Generate a random hex localpart that
    // satisfies the username validation regex (`^[a-z0-9._=\-]{1,255}$`).
    let username_provided = username.is_some();
    let username = match username {
        Some(u) => u.to_string(),
        None => format!("auto{}", &uuid::Uuid::new_v4().as_simple().to_string()[..12]),
    };

    ctx.validator.validate_username(&username)?;
    ctx.validator.validate_password(password)?;

    // P1-1：令牌上的注册范围限制（`allowed_user_ids` / `allowed_email_domains`）此前
    // 只在管理端存取与回显，注册流程从不校验 —— 配了等于没配。这里在建号前落实：
    // 不命中直接拒绝，且 token 不会被消费（建号失败可重试）。
    let registration_email = proof
        .email
        .as_deref()
        .or_else(|| body.get("email").and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty()));
    if let Some(token) = proof.token.as_deref() {
        ctx.registration_token_service
            .check_registration_allowed(token, &username, username_provided, registration_email)
            .await?;
    }

    let displayname = body.get("displayname").and_then(|v| v.as_str());
    let initial_device_display_name = body.get("initial_device_display_name").and_then(|v| v.as_str());

    // D6/R3: Standard register endpoint intentionally ignores the `admin` field.
    // Admin accounts must be created via the shared-secret endpoint
    // (/_synapse/admin/v1/register) for security.
    if body.get("admin").is_some() {
        tracing::warn!(
            username = %username,
            "Register request included 'admin' field; ignoring. Use /_synapse/admin/v1/register for admin account creation."
        );
    }

    let rate_limit = &ctx.config.rate_limit;
    let client_ip = effective_client_ip(
        &headers,
        peer.0,
        rate_limit.trust_forwarded,
        &rate_limit.ip_header_priority,
        &rate_limit.trusted_proxies,
    );
    let user_agent = headers.get(axum::http::header::USER_AGENT).and_then(|value| {
        let Ok(text) = value.to_str() else {
            return None;
        };
        Some(text)
    });

    // Atomically reserve the registration token before account creation so
    // concurrent requests cannot all pass validation and exceed the quota.
    let token_id = if let Some(token) = proof.token.as_deref() {
        match ctx.registration_token_service.reserve_token(token).await? {
            Some(id) => Some(id),
            None => return Err(ApiError::bad_request("Registration token is invalid or exhausted".to_string())),
        }
    } else {
        None
    };

    let response = match ctx
        .registration_service
        .register_user(&username, password, displayname, initial_device_display_name)
        .await
    {
        Ok(response) => response,
        Err(error) => {
            if let Some(token_id) = token_id {
                if let Err(release_error) = ctx.registration_token_service.release_token_reservation(token_id).await {
                    tracing::error!(token_id, error = %release_error, "Failed to release registration token reservation");
                }
            }
            return Err(error);
        }
    };
    let user_id = response.get("user_id").and_then(Value::as_str).unwrap_or_default().to_string();

    if let Some(email) = proof.email.as_deref() {
        let now = synapse_common::current_timestamp_millis();
        match ctx.account_identity_service.add_verified_threepid(&user_id, "email", email, now, now).await {
            Ok(1) => {
                ::tracing::info!(user_id = %user_id, "Email verified during registration");
            }
            Ok(_) => {
                ::tracing::error!(
                    target: "security_audit",
                    user_id = %user_id,
                    "注册成功但邮箱已被其他账号占用，未能绑定"
                );
            }
            Err(err) => {
                ::tracing::error!(
                    target: "security_audit",
                    user_id = %user_id,
                    error = %err,
                    "注册成功但绑定已验证邮箱失败"
                );
            }
        }
    }

    // 注册 token 已在建号前原子占用；这里只补记用量审计行，失败不影响已成功注册。
    if let (Some(token), Some(token_id)) = (proof.token.as_deref(), token_id) {
        if let Err(err) = ctx
            .registration_token_service
            .record_token_usage(synapse_services::registration_token_service::TokenAuditInput {
                token_id,
                token,
                user_id: &user_id,
                username: Some(&username),
                email: registration_email,
                ip_address: Some(&client_ip),
                user_agent,
            })
            .await
        {
            tracing::error!(user_id = %user_id, "注册成功但记录注册 token 用量失败: {err}");
        }
    }
    if let Some(captcha_id) = proof.captcha_id {
        if let Err(err) = ctx.captcha_service.invalidate_captcha(&captcha_id).await {
            tracing::error!(captcha_id = %captcha_id, "注册成功但作废 captcha 失败: {err}");
        }
    }

    if let Some(context) = client_proof.as_ref() {
        let access_token = response.get("access_token").and_then(Value::as_str).unwrap_or_default();
        let refresh_token = response.get("refresh_token").and_then(Value::as_str).unwrap_or_default();
        let mut tokens: Vec<(&str, &str)> = Vec::with_capacity(2);
        if !access_token.is_empty() {
            tokens.push((access_token, "access"));
        }
        if !refresh_token.is_empty() {
            tokens.push((refresh_token, "refresh"));
        }
        let device_id = response.get("device_id").and_then(Value::as_str).unwrap_or_default();
        bind_new_session_tokens(&state, Some(context), &headers, &user_id, device_id, &tokens).await?;
    }

    Ok(Json(response).into_response())
}

/// 401 UIA challenge for `POST /register`.
///
/// WEB-05：flows 与 `POST /register` 的阶段门禁同源
/// （[`auth_capabilities::registration_uia_flows`]），两者不会漂移。
fn registration_uia_challenge(config: &synapse_common::config::Config, errcode: &str, error: &str) -> Response {
    let flows: Vec<Value> =
        auth_capabilities::registration_uia_flows(config).iter().map(|flow| json!({ "stages": flow.stages })).collect();
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "errcode": errcode,
            "error": error,
            "flows": flows,
            "params": {},
            "session": uuid::Uuid::new_v4().to_string()
        })),
    )
        .into_response()
}

/// 通过注册门禁后需要兑现的凭证。
#[derive(Debug, Default)]
struct RegistrationProof {
    /// `m.login.registration_token` 阶段携带的注册 token（成功建号后消费）。
    token: Option<String>,
    /// `captcha` 阶段通过的 captcha id（成功建号后作废，防止复用）。
    captcha_id: Option<String>,
    /// `m.login.email.identity` 阶段已校验的邮箱（成功建号后绑定）。
    email: Option<String>,
}

/// 校验 `auth` 指向的阶段，并按阶段校验/记录凭证。
///
/// 错误统一包装成 [`Response`]（challenge 或 JSON 错误），并由调用方直接返回；
/// `Box` 是为了不触发 `clippy::result_large_err`。
async fn verify_registration_auth(ctx: &RegisterContext, auth: &Value) -> Result<RegistrationProof, Box<Response>> {
    let error_response = |err: ApiError| Box::new(err.into_response());
    let challenge = |message: &str| Box::new(registration_uia_challenge(&ctx.config, "M_UIA_REQUIRED", message));

    let Some(auth_type) = auth.get("type").and_then(Value::as_str) else {
        return Err(challenge("User-Interactive Authentication required"));
    };

    let captcha_required = ctx.config.server.enable_registration_captcha;
    // CS-12：阶段门禁与 `GET /register/flows` 广播同源（单一真源模块）。
    if !auth_capabilities::registration_stage_enabled(&ctx.config, auth_type) {
        return Err(challenge(&format!("Unrecognised auth type: {auth_type}")));
    }
    let mut proof = match auth_type {
        auth_capabilities::AUTH_TYPE_DUMMY => RegistrationProof::default(),
        auth_capabilities::AUTH_TYPE_REGISTRATION_CAPTCHA => {
            let captcha_id = require_auth_str(auth, "captcha_id").ok_or_else(|| error_response(missing_captcha()))?;
            let code = require_auth_str(auth, "code").ok_or_else(|| error_response(missing_captcha()))?;
            verify_captcha(ctx, &captcha_id, &code).await.map_err(error_response)?;
            RegistrationProof { captcha_id: Some(captcha_id), ..Default::default() }
        }
        auth_capabilities::AUTH_TYPE_EMAIL_IDENTITY => {
            let threepid_creds = auth.get("threepid_creds").unwrap_or(auth);
            let sid = require_auth_str(threepid_creds, "sid")
                .ok_or_else(|| error_response(ApiError::bad_request("Session ID (sid) is required".to_string())))?;
            let client_secret = require_auth_str(threepid_creds, "client_secret")
                .ok_or_else(|| error_response(ApiError::bad_request("Client secret is required".to_string())))?;
            let sid_int: i64 = sid
                .parse()
                .map_err(|_| error_response(ApiError::bad_request("Invalid session ID format".to_string())))?;

            let verification_token = ctx
                .email_verification_service
                .claim_used_token_with_secret(sid_int, &client_secret)
                .await
                .map_err(|e| {
                    if e.http_status() == StatusCode::BAD_REQUEST {
                        error_response(e)
                    } else {
                        tracing::error!(sid = sid_int, error = %e, "Failed to claim registration email token");
                        error_response(ApiError::database("Database error".to_string()))
                    }
                })?
                .ok_or_else(|| {
                    error_response(ApiError::bad_request(
                        "Verification session is invalid, expired, or has not been submitted".to_string(),
                    ))
                })?;

            let session_purpose =
                verification_token.session_data.as_ref().and_then(|data| data.get("purpose")).and_then(Value::as_str);
            if session_purpose != Some(RequestTokenPurpose::Register.as_str()) || verification_token.user_id.is_some() {
                return Err(error_response(ApiError::bad_request(
                    "Verification session is not valid for registration".to_string(),
                )));
            }
            if ctx.validator.validate_email(&verification_token.email).is_err() {
                return Err(error_response(ApiError::bad_request("Invalid email address format".to_string())));
            }

            // requestToken 阶段允许对已注册邮箱返回占位会话以防枚举；真正建号前必须拒绝。
            if ctx
                .account_identity_service
                .resolve_user_id_by_email(&verification_token.email, "register")
                .await
                .is_some()
            {
                return Err(error_response(
                    ApiError::bad_request("Email is already in use".to_string())
                        .with_code(synapse_common::MatrixErrorCode::ThreepidInUse),
                ));
            }

            RegistrationProof { email: Some(verification_token.email), ..Default::default() }
        }
        auth_capabilities::AUTH_TYPE_REGISTRATION_TOKEN => {
            let token = require_auth_str(auth, "token")
                .ok_or_else(|| error_response(ApiError::bad_request("Registration token required".to_string())))?;
            validate_registration_token(ctx, &token).await.map_err(error_response)?;
            RegistrationProof { token: Some(token), ..Default::default() }
        }
        other => return Err(challenge(&format!("Unrecognised auth type: {other}"))),
    };

    // 门禁是合取语义：开启注册令牌/captcha 后，任选其它 UIA 阶段都不能跳过
    // 这些硬性校验。client 可把 token / captcha_id / code 放在同一个 auth 对象里。
    if ctx.config.server.registration_requires_token && proof.token.is_none() {
        let token = require_auth_str(auth, "token")
            .ok_or_else(|| error_response(ApiError::bad_request("Registration token required".to_string())))?;
        validate_registration_token(ctx, &token).await.map_err(error_response)?;
        proof.token = Some(token);
    }
    if captcha_required && proof.captcha_id.is_none() {
        let captcha_id = require_auth_str(auth, "captcha_id").ok_or_else(|| error_response(missing_captcha()))?;
        let code = require_auth_str(auth, "code").ok_or_else(|| error_response(missing_captcha()))?;
        verify_captcha(ctx, &captcha_id, &code).await.map_err(error_response)?;
        proof.captcha_id = Some(captcha_id);
    }
    Ok(proof)
}

fn require_auth_str(auth: &Value, field: &str) -> Option<String> {
    auth.get(field).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty()).map(ToString::to_string)
}

fn missing_captcha() -> ApiError {
    ApiError::bad_request("captcha_id and code are required when registration captcha is enabled".to_string())
}

async fn verify_captcha(ctx: &RegisterContext, captcha_id: &str, code: &str) -> Result<(), ApiError> {
    let verified = ctx
        .captcha_service
        .verify_captcha(VerifyCaptchaRequest { captcha_id: captcha_id.to_string(), code: code.to_string() })
        .await?;
    if verified {
        Ok(())
    } else {
        Err(ApiError::bad_request("Invalid or expired captcha".to_string()))
    }
}

async fn validate_registration_token(ctx: &RegisterContext, token: &str) -> Result<(), ApiError> {
    let result = ctx.registration_token_service.validate_token(token).await?;
    if result.is_valid {
        Ok(())
    } else {
        Err(ApiError::forbidden(result.error_message.unwrap_or_else(|| "Invalid registration token".to_string())))
    }
}

/// 若请求携带的 token 属于某个应用服务，返回该服务（MSC4190 的注册身份判据）。
///
/// 只在**确实带了 `Authorization`** 时才尝试解析：普通客户端不带 token、或带的是用户
/// token 时一律按普通注册处理（`validate_token` 不认用户 token ⇒ 落到 `None`）。
async fn appservice_for_register(
    ctx: &RegisterContext,
    headers: &HeaderMap,
) -> Result<Option<synapse_services::application_service::ApplicationService>, ApiError> {
    if !headers.contains_key(axum::http::header::AUTHORIZATION) {
        return Ok(None);
    }
    let Ok(as_token) = crate::routes::app_service::extract_as_token(headers) else {
        return Ok(None);
    };
    match ctx.app_service_manager.validate_token(&as_token).await {
        Ok(service) => Ok(Some(service)),
        // 不是 AS token：按普通注册继续，让后面的分支给出 `password required` 或 401，
        // 避免把普通客户端误判成 AS（误判的代价是它永远注册不上）。
        Err(_) => Ok(None),
    }
}

/// MSC4190 的注册语义：**只建用户、不登录**。
///
/// 三条判据（缺一条就偏离上游）：
/// 1. `inhibit_login` 必须显式为 `true` —— 否则 400 `M_APPSERVICE_LOGIN_UNSUPPORTED`。
///    这条路径**不签发 token**；静默忽略会让 AS 以为拿到了会话。
/// 2. 用户必须落在该 AS 的 `users` 命名空间内（**任一条目即可**，不要求 `exclusive`，
///    与上游 `is_interested_in_user` 同口径；`exclusive` 只在 `/login` 冒充时要求）。
/// 3. 响应只有 `user_id`（+ `well_known`），**没有** `access_token` / `device_id`。
async fn register_appservice_user(
    ctx: &RegisterContext,
    service: &synapse_services::application_service::ApplicationService,
    body: &Value,
) -> Result<Response, ApiError> {
    let inhibit_login = body.get("inhibit_login").and_then(Value::as_bool).unwrap_or(false);
    if !inhibit_login {
        return Err(ApiError::appservice_login_unsupported(
            "Application services must register users with 'inhibit_login' set to true",
        ));
    }

    let username = body.get("username").and_then(Value::as_str).ok_or_else(|| {
        ApiError::bad_request("username is required for application service registration".to_string())
    })?;

    let user_id = format!("@{username}:{}", ctx.server_name);
    if !ctx.app_service_manager.is_interested_in_user(service, &user_id) {
        return Err(ApiError::forbidden(
            "Cannot register this user: it is outside the application service's user namespace".to_string(),
        ));
    }

    let displayname = body.get("displayname").and_then(Value::as_str);
    let user = ctx.credential_auth.register_without_login(username, displayname).await?;

    Ok(Json(json!({
        "user_id": user.user_id,
        "well_known": {
            "m.homeserver": { "base_url": ctx.config.server.get_public_baseurl() }
        }
    }))
    .into_response())
}

/// Query parameters accepted by [`check_username_availability`].
///
/// Deliberately **not** `deny_unknown_fields`: the handler used to take a bare
/// `Query<Value>` and ignored unknown parameters. `username` stays optional at
/// the serde layer so the missing-parameter answer keeps its Matrix
/// `M_BAD_REQUEST` body.
#[derive(Debug, Deserialize)]
pub(crate) struct RegisterAvailableParams {
    username: Option<String>,
}

/// WEB-28: decide whether `GET /register/available` may reveal the exact
/// availability of a localpart.
///
/// Anonymous callers always get `available: true` for any well-formed localpart,
/// so the endpoint is not an account-membership oracle. An authenticated caller
/// (who already has an account) gets the precise answer, unless the deployment
/// opted into `inhibit_user_in_use_error`, which suppresses it for everyone.
fn should_reveal_username_availability(is_authenticated: bool, inhibit_user_in_use_error: bool) -> bool {
    is_authenticated && !inhibit_user_in_use_error
}

/// See [`check_username_availability`].
pub(crate) async fn check_username_availability(
    State(ctx): State<AuthContext>,
    auth: OptionalAuthenticatedUser,
    MatrixQuery(params): MatrixQuery<RegisterAvailableParams>,
) -> Result<Json<Value>, ApiError> {
    let username = params.username.as_deref().ok_or_else(|| ApiError::bad_request("Username required".to_string()))?;

    if let Err(e) = ctx.validator.validate_username(username) {
        return Err(e.into());
    }

    // `inhibit_user_in_use_error` (upstream parity, default `false`): report every
    // well-formed localpart as available **without touching the users table**, so
    // this endpoint stops being a membership oracle. Registration still rejects a
    // conflicting localpart when it *completes* (the unique-violation path in
    // `synapse-services/src/auth/register.rs`), which upstream keeps even with the
    // flag on.
    //
    // WEB-28: the same oracle exists for *anonymous* callers even when the flag is
    // off. Without a token, report `available: true` unconditionally; only an
    // authenticated caller gets the exact answer (see
    // `should_reveal_username_availability`).
    //
    // The syntax check above stays unconditional on purpose: an invalid localpart
    // is rejected regardless of which accounts exist, so a 400 here leaks nothing.
    if !should_reveal_username_availability(auth.user_id.is_some(), ctx.config.server.inhibit_user_in_use_error) {
        return Ok(Json(json!({
            "available": true,
            "username": username
        })));
    }

    let user_id = format!("@{}:{}", username, ctx.server_name);
    // U-2: username availability is an *existence* probe, not an authorization
    // one. A deactivated account's row still exists and `register_with_device_name`
    // enforces uniqueness with an INSERT (users.user_id PK), so reporting the
    // name as available would be a lie that the registration path then rejects
    // with M_USER_IN_USE. Hence the row-existence predicate here.
    let exists = ctx.account_identity_service.user_exists(&user_id).await?;

    Ok(Json(json!({
        "available": !exists,
        "username": username
    })))
}

#[cfg(test)]
mod tests;
