use crate::routes::MatrixJson;
use crate::routes::context::AdminContext;
use crate::routes::extractors::MatrixQuery;
use crate::routes::{AdminUser, AppState};
use axum::{Json, extract::State, http::HeaderMap, response::IntoResponse};
use serde::{Deserialize, Serialize};
use synapse_common::error::ApiError;
use synapse_services::captcha_service::{SendCaptchaRequest, VerifyCaptchaRequest};

/// The `SendCaptchaQuery` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendCaptchaQuery {
    /// The `captcha_type` field.
    pub captcha_type: String,
    /// The `target` field.
    pub target: String,
    /// The `template_name` field.
    pub template_name: Option<String>,
}

/// The `SendCaptchaBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendCaptchaBody {
    /// The `captcha_type` field.
    pub captcha_type: String,
    /// The `target` field.
    pub target: String,
    /// The `template_name` field.
    pub template_name: Option<String>,
}

/// The `VerifyCaptchaBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyCaptchaBody {
    /// The `captcha_id` field.
    pub captcha_id: String,
    /// The `code` field.
    pub code: String,
}

/// The `CaptchaResponse` struct.
#[derive(Debug, Serialize)]
pub struct CaptchaResponse {
    /// The `captcha_id` field.
    pub captcha_id: String,
    /// The `expires_in` field.
    pub expires_in: i64,
    /// The `captcha_type` field.
    pub captcha_type: String,
}

/// The `VerifyResponse` struct.
#[derive(Debug, Serialize)]
pub struct VerifyResponse {
    #[serde(rename = "verified")]
    /// The `is_verified` field.
    pub is_verified: bool,
}

/// See [`send_captcha`].
///
/// `pub(crate)`：签名里出现 `PeerAddr`（`pub(crate)`），不能对外暴露。
pub(crate) async fn send_captcha(
    State(ctx): State<AdminContext>,
    peer: crate::utils::ip::PeerAddr,
    headers: HeaderMap,
    MatrixJson(body): MatrixJson<SendCaptchaBody>,
) -> Result<impl IntoResponse, ApiError> {
    let request =
        SendCaptchaRequest { captcha_type: body.captcha_type, target: body.target, template_name: body.template_name };

    // WEB-14: 之前这里传 `None, None`，captcha 服务因此拿不到请求 IP / UA，
    // IP 级限流整段失效——可以对任意邮箱/手机号群发。取 IP 的口径与登录锁定、
    // 限流器完全一致（`effective_client_ip`：按 `trust_forwarded` 与可信代理决定
    // 是否采信 `X-Forwarded-For`），否则两者会对同一个客户端得出不同 IP。
    let rate_limit = &ctx.config.rate_limit;
    let client_ip = crate::utils::ip::effective_client_ip(
        &headers,
        peer.0,
        rate_limit.trust_forwarded,
        &rate_limit.ip_header_priority,
        &rate_limit.trusted_proxies,
    );
    let user_agent = headers.get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok());

    let response = ctx.captcha_service.send_captcha(request, Some(&client_ip), user_agent).await?;

    Ok(Json(CaptchaResponse {
        captcha_id: response.captcha_id,
        expires_in: response.expires_in,
        captcha_type: response.captcha_type,
    }))
}

/// See [`verify_captcha`].
pub async fn verify_captcha(
    State(ctx): State<AdminContext>,
    MatrixJson(body): MatrixJson<VerifyCaptchaBody>,
) -> Result<impl IntoResponse, ApiError> {
    let request = VerifyCaptchaRequest { captcha_id: body.captcha_id, code: body.code };

    let verified = ctx.captcha_service.verify_captcha(request).await?;

    Ok(Json(VerifyResponse { is_verified: verified }))
}

/// See [`get_captcha_status`].
pub async fn get_captcha_status(
    State(ctx): State<AdminContext>,
    MatrixQuery(query): MatrixQuery<CaptchaIdQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let captcha = ctx
        .captcha_service
        .get_captcha(&query.captcha_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Captcha not found"))?;

    Ok(Json(serde_json::json!({
        "captcha_id": captcha.captcha_id,
        "captcha_type": captcha.captcha_type,
        // WEB-27: this route is public; only a masked hint of where the code
        // went is returned, never the full email address / phone number.
        "target": mask_captcha_target(&captcha.target),
        "status": captcha.status,
        "attempt_count": captcha.attempt_count,
        "max_attempts": captcha.max_attempts,
        "expires_at": captcha.expires_at,
        "created_at": captcha.created_ts,
    })))
}

/// The `CaptchaIdQuery` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptchaIdQuery {
    /// The `captcha_id` field.
    pub captcha_id: String,
}

/// WEB-27: mask an email/phone target for the public status endpoint.
///
/// Email keeps the first two localpart characters and the domain
/// (`al***@example.com`); a phone number keeps its last four digits
/// (`***1234`); anything too short collapses to `***`.
fn mask_captcha_target(target: &str) -> String {
    if let Some((local, domain)) = target.split_once('@') {
        let visible: String = local.chars().take(2).collect();
        return format!("{visible}***@{domain}");
    }
    let chars: Vec<char> = target.chars().collect();
    if chars.len() <= 4 {
        return "***".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("***{tail}")
}

/// See [`cleanup_expired`].
pub async fn cleanup_expired(
    State(ctx): State<AdminContext>,
    _admin: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    let count = ctx.captcha_service.cleanup_expired().await?;

    Ok(Json(serde_json::json!({
        "cleaned_count": count,
        "message": format!("Cleaned up {} expired captchas", count)
    })))
}

/// See [`create_captcha_router`].
pub fn create_captcha_router(state: &AppState) -> axum::Router<AppState> {
    use axum::routing::*;

    let public_routes = axum::Router::new()
        .route("/_matrix/client/v3/register/captcha/send", post(send_captcha))
        .route("/_matrix/client/v3/register/captcha/verify", post(verify_captcha))
        .route("/_matrix/client/v3/register/captcha/status", get(get_captcha_status))
        .route("/_matrix/client/v3/register/captcha/clean", delete(cleanup_expired));

    let admin_routes = axum::Router::new()
        .route("/_synapse/admin/v1/captcha/cleanup", post(cleanup_expired))
        .route_layer(axum::middleware::from_fn_with_state(
            <crate::routes::context::AdminContext as axum::extract::FromRef<crate::routes::AppState>>::from_ref(state),
            crate::middleware::admin_auth_middleware,
        ));

    public_routes.merge(admin_routes)
}

#[cfg(test)]
mod tests {
    use super::mask_captcha_target;

    #[test]
    fn masks_email_and_phone_targets() {
        assert_eq!(mask_captcha_target("alice@example.com"), "al***@example.com");
        assert_eq!(mask_captcha_target("+8613812345678"), "***5678");
        assert_eq!(mask_captcha_target("123"), "***");
    }
}
