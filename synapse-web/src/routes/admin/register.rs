// 管理后台 - 管理员注册
// 实现 Synapse 兼容的管理员注册 API
// API: /_synapse/admin/v1/register/nonce, /_synapse/admin/v1/register
//
// 安全说明：此 API 默认仅允许从 localhost (127.0.0.1) 调用
// 如需从外部调用，请修改 allow_external_access 配置

use crate::routes::context::AdminContext;
use crate::routes::extractors::localhost_guard::{register_error_response, LocalhostGuard};
use crate::routes::AppState;
use crate::routes::MatrixJson;
use crate::utils::ip::deny_only_forwarded_ip;
use axum::{
    body::Body,
    extract::ConnectInfo,
    extract::State,
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::net::SocketAddr;
use synapse_common::error::MatrixErrorCode;
use synapse_common::ApiError;
use synapse_services::admin_registration_service::AdminRegisterRequest;
use synapse_services::captcha_service::VerifyCaptchaRequest;
use synapse_services::client_access::ClientProofContext;
use validator::Validate;

/// 已构造好的错误响应，装箱以缩小 `Result` 的 Err 变体。
///
/// `axum::response::Response` 直接作 `Err` 会触发 `clippy::result_large_err`；
/// 参照 `ensure_admin_registration_*` 的做法装箱，无需 `#[allow]`。
struct BoxedResponse(Box<Response<Body>>);

impl From<Response<Body>> for BoxedResponse {
    fn from(response: Response<Body>) -> Self {
        Self(Box::new(response))
    }
}

impl axum::response::IntoResponse for BoxedResponse {
    fn into_response(self) -> Response<Body> {
        *self.0
    }
}

/// See [`create_register_router`].
pub fn create_register_router(state: AppState) -> Router<crate::routes::AppState> {
    Router::new()
        .route("/_synapse/admin/v1/register/nonce", get(get_nonce))
        .route("/_synapse/admin/v1/register", post(register))
        .with_state(state)
}

#[derive(Serialize)]
struct NonceResponse {
    nonce: String,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct RegisterRequest {
    #[validate(length(min = 1, max = 255))]
    nonce: String,
    #[validate(length(min = 1, max = 255))]
    username: String,
    #[validate(length(min = 8, max = 512))]
    password: String,
    admin: bool,
    #[validate(length(max = 255))]
    #[serde(default)]
    displayname: Option<String>,
    #[validate(length(min = 1, max = 1024))]
    mac: String,
    #[validate(length(max = 255))]
    #[serde(default)]
    user_type: Option<String>,
    #[validate(length(min = 1, max = 255))]
    #[serde(default)]
    captcha_id: Option<String>,
    #[validate(length(min = 1, max = 32))]
    #[serde(default)]
    captcha_code: Option<String>,
    #[validate(length(min = 1, max = 255))]
    #[serde(default)]
    approval_token: Option<String>,
}

#[derive(Serialize)]
struct RegisterResponse {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    device_id: String,
    user_id: String,
    home_server: String,
}

fn map_admin_register_service_error(error: &ApiError) -> Response<Body> {
    let message = error.message();

    match message.as_str() {
        "Unrecognised nonce" => register_error_response(400, "M_UNKNOWN", &message),
        "HMAC incorrect" => register_error_response(400, "M_UNKNOWN", &message),
        "Admin registration is not enabled" => register_error_response(400, "M_UNKNOWN", &message),
        _ if error.is_conflict() || error.code_is(MatrixErrorCode::UserInUse) => {
            register_error_response(400, "M_USER_IN_USE", "User already exists")
        }
        _ => register_error_response(error.http_status().as_u16(), error.code().as_str(), &message),
    }
}

/// SEC-06: deny-only guard — the result can only cause a rejection, so the
/// forwarded headers are still consulted even though no peer is available here.
fn extract_registration_client_ip(headers: &HeaderMap) -> Option<String> {
    let priority = vec!["x-forwarded-for".to_string(), "x-real-ip".to_string(), "forwarded".to_string()];
    deny_only_forwarded_ip(headers, &priority)
}

fn runtime_environment() -> String {
    std::env::var("RUST_ENV").unwrap_or_else(|_| "production".to_string()).to_ascii_lowercase()
}

fn ensure_admin_registration_environment(production_only: bool) -> Result<(), Box<Response<Body>>> {
    if production_only && runtime_environment() != "production" {
        return Err(Box::new(register_error_response(
            403,
            "M_FORBIDDEN",
            "Admin registration is disabled outside production",
        )));
    }

    Ok(())
}

fn ip_matches_whitelist(ip: IpAddr, whitelist: &[String]) -> bool {
    // 实现已收敛到 `utils::login_lockout::ip_in_allowlist`：此前这里与登录锁定豁免各有一份，
    // 语义微妙的"受信 IP"判断有两份实现本身就是风险（改了一处漏另一处）。
    crate::utils::login_lockout::ip_in_allowlist(ip, whitelist)
}

fn ensure_admin_registration_ip_policy(
    headers: &HeaderMap,
    connect_info: &ConnectInfo<SocketAddr>,
    ip_whitelist: &[String],
) -> Result<(), Box<Response<Body>>> {
    if ip_whitelist.is_empty() {
        return Ok(());
    }

    let remote_ip = connect_info.0.ip();
    if !ip_matches_whitelist(remote_ip, ip_whitelist) {
        return Err(Box::new(register_error_response(
            403,
            "M_FORBIDDEN",
            "Admin registration source IP is not allowed",
        )));
    }

    if let Some(client_ip) = extract_registration_client_ip(headers).and_then(|ip| ip.parse::<IpAddr>().ok()) {
        if !ip_matches_whitelist(client_ip, ip_whitelist) {
            return Err(Box::new(register_error_response(
                403,
                "M_FORBIDDEN",
                "Admin registration source IP is not allowed",
            )));
        }
    }

    Ok(())
}

/// Whether the supplied approval token matches any configured token.
///
/// Constant-time comparison, folded **without** early exit: `iter().any(..)` stops at
/// the first match, so both the byte-wise comparison and the number of candidates
/// inspected would leak through timing. Every other secret check in this crate goes
/// through `secure_compare` — this was the one outlier.
///
/// `secure_compare` also requires equal lengths, so a prefix of a configured token
/// does not match. Tokens are compared byte-for-byte (case-sensitive).
fn approval_token_matches(configured: &[String], provided: &str) -> bool {
    configured.iter().fold(false, |matched, candidate| matched | synapse_common::secure_compare(candidate, provided))
}

async fn verify_additional_registration_controls(
    ctx: &AdminContext,
    payload: &RegisterRequest,
) -> Result<(), BoxedResponse> {
    if ctx.config.admin_registration.require_captcha {
        let captcha_id = payload
            .captcha_id
            .as_ref()
            .ok_or_else(|| register_error_response(400, "M_INVALID_PARAM", "captcha_id is required"))?;
        let captcha_code = payload
            .captcha_code
            .as_ref()
            .ok_or_else(|| register_error_response(400, "M_INVALID_PARAM", "captcha_code is required"))?;

        let verified = ctx
            .captcha_service
            .verify_captcha(VerifyCaptchaRequest { captcha_id: captcha_id.clone(), code: captcha_code.clone() })
            .await
            .map_err(|e| register_error_response(400, "M_FORBIDDEN", &e.to_string()))?;

        if !verified {
            return Err(register_error_response(400, "M_FORBIDDEN", "Captcha verification failed").into());
        }
    }

    if ctx.config.admin_registration.require_manual_approval {
        let approval_token = payload
            .approval_token
            .as_ref()
            .ok_or_else(|| register_error_response(400, "M_INVALID_PARAM", "approval_token is required"))?;

        if !approval_token_matches(&ctx.config.admin_registration.approval_tokens, approval_token) {
            return Err(register_error_response(403, "M_FORBIDDEN", "Manual approval token is invalid").into());
        }
    }

    Ok(())
}

/// 获取 nonce
async fn get_nonce(
    State(ctx): State<AdminContext>,
    _guard: LocalhostGuard,
    headers: HeaderMap,
    connect_info: ConnectInfo<SocketAddr>,
) -> Result<Json<NonceResponse>, BoxedResponse> {
    let config = &ctx.config;

    // 检查是否启用
    if !config.admin_registration.enabled {
        return Err(register_error_response(400, "M_UNKNOWN", "Admin registration is not enabled").into());
    }

    // 检查 shared_secret
    if config.admin_registration.shared_secret.is_empty() {
        return Err(register_error_response(400, "M_UNKNOWN", "Shared secret is not configured").into());
    }

    ensure_admin_registration_environment(config.admin_registration.production_only).map_err(|response| *response)?;
    ensure_admin_registration_ip_policy(&headers, &connect_info, &config.admin_registration.ip_whitelist)
        .map_err(|response| *response)?;

    let response =
        ctx.admin_registration_service.generate_nonce().await.map_err(|e| map_admin_register_service_error(&e))?;

    Ok(Json(NonceResponse { nonce: response.nonce }))
}

/// 注册管理员账号
async fn register(
    State(ctx): State<AdminContext>,
    State(state): State<AppState>,
    proof: Option<Extension<ClientProofContext>>,
    _guard: LocalhostGuard,
    headers: HeaderMap,
    connect_info: ConnectInfo<SocketAddr>,
    MatrixJson(payload): MatrixJson<RegisterRequest>,
) -> Result<Json<RegisterResponse>, BoxedResponse> {
    let proof = proof.map(|Extension(context)| context);

    // Validate input
    if let Err(e) = payload.validate() {
        return Err(register_error_response(400, "M_INVALID_PARAM", &format!("Validation error: {e}")).into());
    }

    let config = &ctx.config;

    // 检查是否启用
    if !config.admin_registration.enabled {
        return Err(register_error_response(400, "M_UNKNOWN", "Admin registration is not enabled").into());
    }

    ensure_admin_registration_environment(config.admin_registration.production_only).map_err(|response| *response)?;
    ensure_admin_registration_ip_policy(&headers, &connect_info, &config.admin_registration.ip_whitelist)
        .map_err(|response| *response)?;
    verify_additional_registration_controls(&ctx, &payload).await?;

    let display_name = payload.displayname.clone().unwrap_or_else(|| payload.username.clone());
    let response = ctx
        .admin_registration_service
        .register_admin_user(AdminRegisterRequest {
            nonce: payload.nonce.clone(),
            username: payload.username.clone(),
            password: payload.password.clone(),
            admin: Some(payload.admin),
            user_type: payload.user_type.clone(),
            displayname: Some(display_name),
            mac: payload.mac.clone(),
        })
        .await
        .map_err(|e| map_admin_register_service_error(&e))?;

    // 管理员注册属于匿名路由，签发出的 access/refresh token 需要同样绑定到
    // 当前设备安装，否则在 app_only 模式下首个带 Proof 的请求会因缺少绑定被拒绝。
    crate::routes::client_access::bind_new_session_tokens(
        &state,
        proof.as_ref(),
        &headers,
        &response.user_id,
        &response.device_id,
        &[(&response.access_token, "access"), (&response.refresh_token, "refresh")],
    )
    .await
    .map_err(|error| BoxedResponse::from(error.into_response()))?;

    crate::routes::client_access::log_security_audit(
        "admin.user.register",
        &crate::routes::client_access::audit_request_id(&headers),
        &response.user_id,
        &crate::routes::client_access::audit_install_id(proof.as_ref(), &headers),
        &crate::routes::client_access::signing_kid_for_audit(),
        &format!("device_id={}", response.device_id),
    );

    Ok(Json(RegisterResponse {
        access_token: response.access_token,
        refresh_token: response.refresh_token,
        expires_in: response.expires_in.max(0) as u64,
        device_id: response.device_id,
        user_id: response.user_id,
        home_server: response.home_server,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_admin_registration_environment_blocks_non_production() {
        let _guard = synapse_test_utils::env_lock();
        let mut env = synapse_test_utils::EnvGuard::new();
        env.set("RUST_ENV", "development");
        let result = ensure_admin_registration_environment(true);
        assert!(result.is_err());
    }

    #[test]
    fn test_ip_matches_whitelist_supports_ip_and_cidr() {
        let whitelist = vec!["127.0.0.1".to_string(), "10.0.0.0/8".to_string()];
        assert!(ip_matches_whitelist("127.0.0.1".parse().unwrap(), &whitelist));
        assert!(ip_matches_whitelist("10.10.1.3".parse().unwrap(), &whitelist));
        assert!(!ip_matches_whitelist("192.168.1.10".parse().unwrap(), &whitelist));
    }

    // The approval-token branch of `verify_additional_registration_controls` had no
    // coverage at all before these tests; `require_manual_approval: true` never
    // appeared in any fixture.
    #[test]
    fn approval_token_matches_any_configured_token() {
        let configured = vec!["first-approval-token".to_string(), "second-approval-token".to_string()];
        assert!(approval_token_matches(&configured, "first-approval-token"));
        // The fold must reach the last candidate as well as the first.
        assert!(approval_token_matches(&configured, "second-approval-token"));
    }

    #[test]
    fn approval_token_rejects_unknown_empty_and_prefix_values() {
        let configured = vec!["a-configured-approval-token".to_string()];
        assert!(!approval_token_matches(&configured, "a-configured-approval-toke"));
        assert!(!approval_token_matches(&configured, "a-configured-approval-token-plus"));
        assert!(!approval_token_matches(&configured, "A-CONFIGURED-APPROVAL-TOKEN"));
        assert!(!approval_token_matches(&configured, ""));
        // No tokens configured means manual approval can never be satisfied.
        assert!(!approval_token_matches(&[], "a-configured-approval-token"));
    }
}
