//! CAS browser-facing redirect, login page, and ticket-issuing callback.

use super::*;
use crate::routes::extractors::MatrixQuery;
use crate::utils::ip::{effective_client_ip, PeerAddr};
use crate::utils::password_login::{authenticate_local_password, PasswordLoginContext, PasswordLoginRequest};
use axum::http::{header, HeaderMap};
use axum::Form;
use synapse_common::MatrixErrorCode;

/// SEC-09: `redirect_after` must be a **same-origin path**.
///
/// The value is carried into `/login?service=<encoded>`, and the login page
/// sends the browser on to that `service` after authentication. Accepting an
/// absolute URL (or a protocol-relative `//host`, or the `/\host` form that
/// browsers normalise to `//host`) would turn this endpoint into an open
/// redirect, so anything that is not a plain local path is rejected.
pub(super) fn is_same_origin_path(url: &str) -> bool {
    url.starts_with('/') && !url.starts_with("//") && !url.contains('\\') && !url.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// Matrix 客户端 CAS 回调路径，`service` 只允许指向它，避免登录页被当成开放跳板。
const MATRIX_CAS_CALLBACK_PATH: &str = "/_matrix/client/v3/login/sso/redirect/cas/callback";

pub(super) fn matrix_cas_service(redirect_after: &str) -> String {
    format!("{MATRIX_CAS_CALLBACK_PATH}?redirect_after={}", urlencoding::encode(redirect_after))
}

pub(super) fn is_matrix_cas_service(service: &str) -> bool {
    let prefix = format!("{MATRIX_CAS_CALLBACK_PATH}?redirect_after=");
    if !service.starts_with(&prefix) || service.len() <= prefix.len() {
        return false;
    }
    // 原始字节层面不允许控制字符与反斜杠。
    if service.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'\\') {
        return false;
    }
    // 百分号编码后的控制字符 / 反斜杠解码后会破坏重定向语义，同样拒绝。
    let bytes = &service.as_bytes()[prefix.len()..];
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%' {
            if let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                let value = hi * 16 + lo;
                if value < 0x20 || value == 0x7f || value == b'\\' {
                    return false;
                }
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    true
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(super) fn append_ticket(service: &str, ticket: &str) -> String {
    let sep = if service.contains('?') { '&' } else { '?' };
    format!("{service}{sep}ticket={}", urlencoding::encode(ticket))
}

pub(super) fn build_client_redirect(redirect_after: &str, login_token: &str) -> String {
    let sep = if redirect_after.contains('?') { '&' } else { '?' };
    format!("{redirect_after}{sep}loginToken={}", urlencoding::encode(login_token))
}

pub(super) fn escape_html(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

pub(super) async fn cas_sso_redirect(
    State(ctx): State<SsoContext>,
    MatrixQuery(params): MatrixQuery<SsoRedirectQuery>,
) -> Result<axum::response::Response, ApiError> {
    if ctx.cas_service.is_configured().await {
        // `redirect_after` is required: this endpoint exists to hand the browser
        // to CAS and then back to a chosen page. Defaulting to `/login` turned
        // "the caller forgot the parameter" into a silent redirect at 302, which
        // hides the integration bug and looks like a successful SSO start.
        // Synapse answers `M_MISSING_PARAM` here; so do we. An empty value is
        // the same omission, not a path.
        let redirect = params
            .redirect_after
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ApiError::missing_param("Missing required query parameter: redirect_after"))?;

        if !is_same_origin_path(redirect) {
            // Deliberately not echoing the value back: it is attacker-controlled.
            return Err(ApiError::invalid_param("redirect_after must be a same-origin path"));
        }

        // Hand the browser to the built-in CAS login page, with the Matrix
        // callback (carrying the validated `redirect_after`) as `service`.
        // The login page only accepts this callback path as `service`, so the
        // endpoint cannot be turned into an open redirect via `service`.
        let service = matrix_cas_service(redirect);
        let location = format!("/_synapse/cas/login?service={}", urlencoding::encode(&service));
        return Ok((StatusCode::FOUND, [(header::LOCATION, location)]).into_response());
    }
    Err(ApiError::bad_request("CAS SSO is not configured".to_string()))
}

#[derive(Debug, Deserialize)]
pub(super) struct SsoRedirectQuery {
    redirect_after: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct SsoCallbackQuery {
    redirect_after: Option<String>,
    ticket: Option<String>,
}

pub(super) async fn cas_sso_callback(
    State(ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<SsoCallbackQuery>,
) -> Result<Response, ApiError> {
    let redirect_after = query
        .redirect_after
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::missing_param("Missing required query parameter: redirect_after"))?;
    if !is_same_origin_path(&redirect_after) {
        return Err(ApiError::invalid_param("redirect_after must be a same-origin path"));
    }
    let ticket = query
        .ticket
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::missing_param("Missing required query parameter: ticket"))?;

    let service = matrix_cas_service(&redirect_after);
    let validated = ctx
        .cas_service
        .validate_service_ticket(&ticket, &service)
        .await?
        .ok_or_else(|| ApiError::forbidden("Invalid or expired CAS ticket"))?;

    let login_token = ctx.login_token_service.generate(&validated.user_id, None).await?;

    Ok((StatusCode::FOUND, [(header::LOCATION, build_client_redirect(&redirect_after, &login_token))]).into_response())
}

#[derive(Debug, Deserialize)]
pub(super) struct CasLoginForm {
    service: String,
    username: String,
    password: String,
    /// 管理员 MFA 验证码。非管理员留空即可。
    mfa_code: Option<String>,
}

fn html_response(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], body)
        .into_response()
}

pub(super) fn render_login_page(service: &str, error: Option<&str>) -> String {
    let service = escape_html(service);
    let error = error.map_or_else(String::new, |msg| format!(r#"<p class="error">{}</p>"#, escape_html(msg)));
    format!(
        r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>CAS 登录</title>
<style>
:root{{color-scheme:light dark}}
body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#f5f6f8;font-family:system-ui,-apple-system,"Segoe UI",sans-serif}}
.card{{width:320px;padding:28px 24px;border-radius:12px;background:#fff;box-shadow:0 8px 24px rgba(0,0,0,.08)}}
h1{{margin:0 0 8px;font-size:20px}}
p.sub{{margin:0 0 20px;color:#666;font-size:13px}}
label{{display:block;margin:14px 0 6px;font-size:13px;color:#333}}
input{{width:100%;box-sizing:border-box;padding:10px 12px;border:1px solid #d9d9d9;border-radius:8px;font-size:14px}}
button{{width:100%;margin-top:20px;padding:11px;border:0;border-radius:8px;background:#5b6cff;color:#fff;font-size:15px;cursor:pointer}}
.error{{margin:0 0 12px;color:#d03050;font-size:13px}}
</style></head>
<body><main class="card">
<h1>统一身份认证</h1>
<p class="sub">使用矩阵账号登录以继续</p>
{error}
<form method="post" action="/_synapse/cas/login">
<input type="hidden" name="service" value="{service}">
<label for="username">用户名</label>
<input id="username" name="username" autocomplete="username" required>
<label for="password">密码</label>
<input id="password" name="password" type="password" autocomplete="current-password" required>
<label for="mfa_code">管理员 MFA 验证码（如已启用）</label>
<input id="mfa_code" name="mfa_code" inputmode="numeric" autocomplete="one-time-code" maxlength="6">
<button type="submit">登录</button>
</form>
</main></body></html>"#
    )
}

pub(super) async fn cas_login_page(
    State(_ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<ServiceTicketQuery>,
) -> Result<Response, ApiError> {
    if !is_matrix_cas_service(&query.service) {
        return Err(ApiError::invalid_param("service must be the Matrix CAS callback path"));
    }
    Ok(html_response(StatusCode::OK, render_login_page(&query.service, None)))
}

pub(super) async fn cas_login_submit(
    State(ctx): State<SsoContext>,
    peer: PeerAddr,
    headers: HeaderMap,
    Form(form): Form<CasLoginForm>,
) -> Result<Response, ApiError> {
    if !is_matrix_cas_service(&form.service) {
        return Err(ApiError::invalid_param("service must be the Matrix CAS callback path"));
    }
    if form.username.trim().is_empty() || form.password.is_empty() {
        return Ok(html_response(
            StatusCode::UNAUTHORIZED,
            render_login_page(&form.service, Some("请输入用户名和密码")),
        ));
    }

    // 与 `/_matrix/client/v3/login` 共用同一条锁定 + 密码 + 管理员 MFA 链
    // （审计 WEB-02：CAS 表单此前完全绕过锁定与管理员 MFA）。
    let rate_limit = &ctx.config.rate_limit;
    let client_ip = effective_client_ip(
        &headers,
        peer.0,
        rate_limit.trust_forwarded,
        &rate_limit.ip_header_priority,
        &rate_limit.trusted_proxies,
    );
    let login_ctx = PasswordLoginContext {
        cache: ctx.cache.as_ref(),
        config: ctx.config.as_ref(),
        credential_auth: ctx.credential_auth.as_ref(),
        user_service: ctx.user_service.as_ref(),
        account_identity_service: ctx.account_identity_service.as_ref(),
        client_ip: &client_ip,
    };
    let login_req = PasswordLoginRequest {
        username: form.username.trim(),
        password: &form.password,
        device_id: None,
        initial_display_name: None,
        mfa_code: form.mfa_code.as_deref(),
    };

    let user = match authenticate_local_password(&login_ctx, &login_req).await {
        Ok((user, _, _, _)) => user,
        Err(err) if err.code_is(MatrixErrorCode::AdminMfaRequired) => {
            return Ok(html_response(
                StatusCode::UNAUTHORIZED,
                render_login_page(&form.service, Some("请输入管理员 MFA 验证码")),
            ));
        }
        Err(err) if err.is_rate_limited() => {
            return Ok(html_response(
                StatusCode::TOO_MANY_REQUESTS,
                render_login_page(&form.service, Some("尝试次数过多，请稍后再试")),
            ));
        }
        Err(err) if err.is_forbidden() || err.is_unauthorized() || err.is_bad_request() => {
            return Ok(html_response(
                StatusCode::UNAUTHORIZED,
                render_login_page(&form.service, Some("用户名、密码或 MFA 验证码错误")),
            ));
        }
        Err(err) => return Err(err),
    };

    let ticket = ctx.cas_service.create_service_ticket(&user.user_id(), &form.service).await?;
    let location = append_ticket(&form.service, &ticket.ticket_id);
    Ok((StatusCode::FOUND, [(header::LOCATION, location)]).into_response())
}
