//! Compatibility surface for the client-server auth endpoints.
//!
//! Handlers are grouped by endpoint family:
//! - this module: registration (`/register`, `/register/available`)
//! - [`login`]: login / logout / refresh / QR token flows
//! - [`tokens`]: email `requestToken` / `submitToken`
//! - [`fallback_pages`]: the spec HTML fallback pages

use crate::routes::context::AuthContext;
use crate::routes::extractors::MatrixJson;
use crate::routes::extractors::MatrixQuery;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use synapse_common::ApiError;

mod fallback_pages;
mod login;
mod tokens;

pub(crate) use fallback_pages::*;
pub(crate) use login::*;
pub(crate) use tokens::*;

#[derive(Debug, Default, Deserialize)]
pub(crate) struct RegisterQuery {
    pub(crate) kind: Option<String>,
}

/// See [`register`].
pub(crate) async fn register(
    State(ctx): State<AuthContext>,
    headers: HeaderMap,
    MatrixQuery(query): MatrixQuery<RegisterQuery>,
    MatrixJson(body): MatrixJson<Value>,
) -> Result<Response, ApiError> {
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

    let username = body.get("username").and_then(|v| v.as_str());
    let password = body.get("password").and_then(|v| v.as_str());

    // P-038: When the `auth` field is absent the request has not completed any
    // UIA stage. Matrix spec requires returning HTTP 401 with the available
    // flows so the client can start the User-Interactive Authentication flow.
    // Returning 200 makes Element interpret the body as a successful
    // registration and crash reading a missing user_id.
    let Some(auth) = body.get("auth") else {
        return Ok(registration_uia_challenge("M_UIA_REQUIRED", "User-Interactive Authentication required"));
    };

    // The `auth` object must name a stage that we actually advertised. Merely
    // checking that `auth` exists let forged stages (`m.login.registration_token`
    // with an arbitrary token, `m.login.terms`, …) skip UIA entirely.
    if let Err(challenge) = check_registration_auth(auth) {
        return Ok(*challenge);
    }

    // Auth field is present. Password is always required for non-guest
    // registration. A missing password at this point is a client error.
    let password = password.ok_or_else(|| ApiError::bad_request("Password required".to_string()))?;

    // P-037: Matrix spec allows servers to auto-generate a localpart when the
    // `username` field is omitted. Generate a random hex localpart that
    // satisfies the username validation regex (`^[a-z0-9._=\-]{1,255}$`).
    let username = match username {
        Some(u) => u.to_string(),
        None => format!("auto{}", &uuid::Uuid::new_v4().as_simple().to_string()[..12]),
    };

    ctx.validator.validate_username(&username)?;
    ctx.validator.validate_password(password)?;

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

    Ok(Json(
        ctx.registration_service.register_user(&username, password, displayname, initial_device_display_name).await?,
    )
    .into_response())
}

/// UIA flows advertised by `POST /register`.
///
/// Single source of truth for both the 401 challenge body and the stage
/// allow-list, so the two can never drift apart.
fn registration_uia_flows() -> Vec<synapse_services::uia_service::UiaFlow> {
    vec![
        synapse_services::uia_service::UiaFlow { stages: vec!["m.login.dummy".to_string()] },
        synapse_services::uia_service::UiaFlow { stages: vec!["m.login.password".to_string()] },
    ]
}

/// 401 UIA challenge for `POST /register`.
fn registration_uia_challenge(errcode: &str, error: &str) -> Response {
    let flows: Vec<Value> = registration_uia_flows().iter().map(|flow| json!({ "stages": flow.stages })).collect();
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

/// Verify that `auth` names a stage we advertise for registration.
///
/// Registration has no account to authenticate against, so the only thing to
/// enforce is that the client did not invent a stage: anything outside the
/// advertised flows gets a fresh 401 challenge instead of a registered user.
///
/// The challenge is boxed: `Response` is large enough to trip
/// `clippy::result_large_err`, and this helper's only caller immediately
/// unwraps the box to return it.
fn check_registration_auth(auth: &Value) -> Result<(), Box<Response>> {
    let Some(auth_type) = auth.get("type").and_then(Value::as_str) else {
        return Err(Box::new(registration_uia_challenge("M_UIA_REQUIRED", "User-Interactive Authentication required")));
    };

    let flows = registration_uia_flows();
    let advertised: Vec<&str> = flows.iter().flat_map(|flow| flow.stages.iter().map(String::as_str)).collect();
    if !advertised.contains(&auth_type) {
        return Err(Box::new(registration_uia_challenge(
            "M_UIA_REQUIRED",
            &format!("Unrecognised auth type: {auth_type}"),
        )));
    }

    Ok(())
}

/// 若请求携带的 token 属于某个应用服务，返回该服务（MSC4190 的注册身份判据）。
///
/// 只在**确实带了 `Authorization`** 时才尝试解析：普通客户端不带 token、或带的是用户
/// token 时一律按普通注册处理（`validate_token` 不认用户 token ⇒ 落到 `None`）。
async fn appservice_for_register(
    ctx: &AuthContext,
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
    ctx: &AuthContext,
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

/// See [`check_username_availability`].
pub(crate) async fn check_username_availability(
    State(ctx): State<AuthContext>,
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
    // The syntax check above stays unconditional on purpose: an invalid localpart
    // is rejected regardless of which accounts exist, so a 400 here leaks nothing.
    if ctx.config.server.inhibit_user_in_use_error {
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
