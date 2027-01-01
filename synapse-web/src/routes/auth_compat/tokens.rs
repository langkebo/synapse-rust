//! Email verification `requestToken` / `submitToken` compatibility layer.

use super::*;
use crate::utils::auth::resolve_request_id;
use rand::TryRngCore;
use synapse_common::MatrixErrorCode;

/// 生成 12 位 base32 邮箱注册验证码（60 位熵），避免 6 位数字可被穷举。
fn generate_email_registration_code() -> Result<String, ApiError> {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    const CODE_LEN: usize = 12;
    let mut bytes = [0u8; CODE_LEN];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|e| ApiError::internal_with_context("OS entropy source unavailable", &e))?;
    // 256 % 32 == 0：直接取低 5 位无取模偏差。
    Ok(bytes.iter().map(|byte| ALPHABET[(byte & 0x1F) as usize] as char).collect())
}

const EMAIL_LOGIN_MAX_FAILURES: u64 = 5;
const EMAIL_LOGIN_FAILURE_TTL_SECS: u64 = 3600;
const EMAIL_RESEND_MAX_PER_HOUR: u64 = 5;
const EMAIL_RESEND_TTL_SECS: u64 = 3600;
const EMAIL_LOCK_BASE_MS: i64 = 5_000;
const EMAIL_LOCK_MAX_MS: i64 = 300_000;

fn client_secret_fingerprint(client_secret: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(client_secret.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn email_attempt_failure_key(sid: i64, client_secret: &str) -> String {
    format!("email_verification:fail:{sid}:{}", client_secret_fingerprint(client_secret))
}

fn email_attempt_lock_key(sid: i64, client_secret: &str) -> String {
    format!("email_verification:lock:{sid}:{}", client_secret_fingerprint(client_secret))
}

/// 计算第 `failures` 次失败后的指数退避锁定时间（毫秒）。
fn email_failure_backoff_ms(failures: u64) -> i64 {
    if failures >= EMAIL_LOGIN_MAX_FAILURES {
        return EMAIL_LOCK_MAX_MS;
    }
    let exponent = failures.saturating_sub(1).min(16) as u32;
    EMAIL_LOCK_BASE_MS.saturating_mul(1_i64 << exponent).min(EMAIL_LOCK_MAX_MS)
}

/// Which `/requestToken` flow is being served.
///
/// The anti-enumeration gate has to know **which** answer about an address's
/// registration state is the sensitive one, because the two directions are
/// opposite: a password reset leaks "no account uses this address", while
/// registration / 3PID-add leak "an account already uses this address".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestTokenPurpose {
    /// `POST /account/password/email/requestToken`.
    PasswordReset,
    /// `POST /register/email/requestToken`.
    Register,
    /// `POST /account/3pid/email/requestToken`.
    ThreePidAdd,
}

impl RequestTokenPurpose {
    /// The `session_data.purpose` marker persisted with the verification
    /// session. The 3PID-add completion path matches on the literal
    /// `"3pid_add"`, so these values are load-bearing.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::PasswordReset => "password_reset",
            Self::Register => "register",
            Self::ThreePidAdd => "3pid_add",
        }
    }
}

/// Does this flow's response have to hide `is_registered`?
///
/// `true` means the observed registration state is exactly the fact an attacker
/// is probing for, so the response must not vary with it. This is the predicate
/// that `request_token_inhibit_3pid_errors` gates.
///
/// Deliberately a pure function so the truth table is exercised by unit tests
/// without needing a live `AuthContext` (an anti-enumeration test that never
/// calls production code cannot fail when the behaviour is removed).
pub(crate) fn hides_registration_state(purpose: RequestTokenPurpose, is_registered: bool) -> bool {
    match purpose {
        // Hides "this address is *not* registered".
        RequestTokenPurpose::PasswordReset => !is_registered,
        // Hides "this address is already taken".
        RequestTokenPurpose::Register | RequestTokenPurpose::ThreePidAdd => is_registered,
    }
}

/// The error returned once `request_token_inhibit_3pid_errors` is turned off.
///
/// Statuses and codes are the ones the Matrix spec documents for these
/// endpoints (both `400`): `M_THREEPID_NOT_FOUND` for the password-reset request
/// (`password_management.yaml`; the spec wording explicitly adds that
/// `M_THREEPID_IN_USE` "may not be returned" here), and `M_THREEPID_IN_USE` for
/// registration — which `/account/3pid/email/requestToken` is specified to
/// mirror (`administrative_contact.yaml`).
pub(crate) fn honest_request_token_error(purpose: RequestTokenPurpose) -> ApiError {
    match purpose {
        RequestTokenPurpose::PasswordReset => ApiError::threepid_not_found("Email not found".to_string()),
        RequestTokenPurpose::Register | RequestTokenPurpose::ThreePidAdd => {
            // Note: 400, not the 409 that `ApiError::threepid_in_use` builds —
            // the spec puts `M_THREEPID_IN_USE` under 400 for this endpoint.
            ApiError::bad_request("Email is already in use".to_string()).with_code(MatrixErrorCode::ThreepidInUse)
        }
    }
}

/// Request body shared by the three email `requestToken` endpoints
/// (`/register`, `/account/password`, `/account/3pid`).
///
/// All fields are `Option` so a missing field keeps producing the Matrix-shaped
/// error message below instead of a serde rejection, and unknown upstream fields
/// stay ignored (no `deny_unknown_fields`).
#[derive(Debug, Deserialize)]
pub struct RequestEmailTokenBody {
    pub email: Option<String>,
    pub client_secret: Option<String>,
    pub send_attempt: Option<u64>,
    /// Optional post-verification redirect target (spec `next_link`). Persisted
    /// with the session so the link can be echoed to downstream consumers.
    pub next_link: Option<String>,
}

/// See [`request_email_verification`].
pub(crate) async fn request_email_verification(
    State(ctx): State<AuthContext>,
    State(state): State<crate::routes::AppState>,
    headers: HeaderMap,
    MatrixJson(body): MatrixJson<RequestEmailTokenBody>,
) -> Result<Json<Value>, ApiError> {
    let request_id = resolve_request_id(&headers);
    request_email_verification_inner(
        &ctx,
        &body,
        "/_matrix/client/v3/register/email/submitToken",
        None,
        RequestTokenPurpose::Register,
        &request_id,
        Some(state.services.admin.security.captcha_service.as_ref()),
    )
    .await
}

/// Issue (or appear to issue) an email verification token for `email`.
///
/// `actor_user_id` is the authenticated caller when the flow has one (3PID-add);
/// `purpose` selects both the persisted session marker and the direction of the
/// anti-enumeration gate.
///
/// Anti-enumeration (`request_token_inhibit_3pid_errors`, default `true`,
/// upstream 20243): when the registration state we just learned is the sensitive
/// one for this flow, the response must not vary with it. A session is still
/// created — so the client gets a *real* `sid` and a byte-identical response —
/// but it is bound to **no** user. Every downstream consumer requires a bound
/// user (the 3PID-add completion path rejects a session without one), so the
/// placeholder can never be redeemed into a password reset or a 3PID binding.
///
/// With the knob off, the honest spec error is returned instead. Either way the
/// caller cannot tell the two registration states apart from this endpoint.
pub(crate) async fn request_email_verification_with_submit_path(
    ctx: &AuthContext,
    body: &RequestEmailTokenBody,
    submit_path: &str,
    actor_user_id: Option<&str>,
    purpose: RequestTokenPurpose,
    request_id: &str,
) -> Result<Json<Value>, ApiError> {
    request_email_verification_inner(ctx, body, submit_path, actor_user_id, purpose, request_id, None).await
}

async fn request_email_verification_inner(
    ctx: &AuthContext,
    body: &RequestEmailTokenBody,
    submit_path: &str,
    actor_user_id: Option<&str>,
    purpose: RequestTokenPurpose,
    request_id: &str,
    captcha_service: Option<&synapse_services::captcha_service::CaptchaService>,
) -> Result<Json<Value>, ApiError> {
    let email = body.email.as_deref().ok_or_else(|| ApiError::bad_request("Email is required".to_string()))?;

    if ctx.validator.validate_email(email).is_err() {
        return Err(ApiError::bad_request("Invalid email address format".to_string()));
    }

    let client_secret =
        body.client_secret.as_deref().ok_or_else(|| ApiError::bad_request("client_secret is required".to_string()))?;

    let _send_attempt = body.send_attempt.unwrap_or(1);

    // 重发频率限制：同一邮箱 + 用途每小时最多 5 次，缓存不可用时 fail-closed。
    let resend_key = format!("email_verification:request:{}:{}", purpose.as_str(), email.to_ascii_lowercase());
    let resend_count = ctx
        .cache
        .increment_counter(&resend_key, EMAIL_RESEND_TTL_SECS)
        .await
        .map_err(|e| ApiError::internal_with_cause("Email verification rate limiter unavailable", e))?;
    if resend_count > EMAIL_RESEND_MAX_PER_HOUR {
        return Err(ApiError::rate_limited_with_retry(EMAIL_RESEND_TTL_SECS * 1000));
    }

    // ── Anti-enumeration gate ────────────────────────────────────────────────
    // Resolve the address once, then decide whether what we learned is something
    // this flow must not disclose.
    let owner_user_id = ctx.account_identity_service.resolve_user_id_by_email(email, request_id).await;
    let is_registered = owner_user_id.is_some();

    if purpose == RequestTokenPurpose::PasswordReset && !is_registered {
        // Operator-side observability only; never surfaced to the client.
        ::tracing::info!(
            request_id = %request_id,
            event = "password_reset_email_not_registered",
            email = %email,
            "Password reset requested for an email with no associated account"
        );
    }

    let must_hide = hides_registration_state(purpose, is_registered);
    if must_hide && !ctx.config.server.request_token_inhibit_3pid_errors {
        return Err(honest_request_token_error(purpose));
    }

    // The session is bound to a user only when this flow legitimately knows one
    // *and* we are not hiding a registration state. Dropping the binding is what
    // makes the placeholder inert.
    let session_user_id: Option<&str> = if must_hide {
        None
    } else {
        match purpose {
            RequestTokenPurpose::PasswordReset => owner_user_id.as_deref(),
            RequestTokenPurpose::Register => None,
            RequestTokenPurpose::ThreePidAdd => actor_user_id,
        }
    };

    let purpose_marker = purpose.as_str();

    let token = if purpose == RequestTokenPurpose::Register {
        generate_email_registration_code().map_err(|e| {
            ::tracing::error!(
                request_id = %request_id,
                purpose = %purpose_marker,
                error = %e,
                "Failed to generate email registration code"
            );
            e
        })?
    } else {
        ctx.credential_auth.generate_email_verification_token().map_err(|e| {
            ::tracing::error!(
                request_id = %request_id,
                purpose = %purpose_marker,
                error = %e,
                "Failed to generate email verification token"
            );
            e
        })?
    };

    let mut session_data = serde_json::json!({
        "client_secret": client_secret,
        "purpose": purpose_marker,
    });
    // `next_link` has no dedicated column; it rides along in the session payload
    // so the redirect target is not lost between requestToken and submitToken.
    if let Some(next_link) = body.next_link.as_deref() {
        session_data["next_link"] = serde_json::json!(next_link);
    }

    let token_id = ctx
        .email_verification_service
        .create_verification_token(email, &token, 3600, session_user_id, Some(session_data))
        .await
        .map_err(|e| {
            ::tracing::error!(
                request_id = %request_id,
                purpose = %purpose_marker,
                email = %email,
                user_id = ?session_user_id,
                error = %e,
                "Failed to store email verification token"
            );
            ApiError::internal("Failed to store verification token. Please try again later.".to_string())
        })?;

    if purpose == RequestTokenPurpose::Register && ctx.config.smtp.enabled {
        let captcha_service =
            captcha_service.ok_or_else(|| ApiError::internal("Email delivery service unavailable".to_string()))?;
        let content = format!(
            "您的邮箱注册验证码为：{token}\n\n验证码 60 分钟内有效，请勿泄露给他人。\n如果这不是您本人的操作，请忽略此邮件。"
        );
        captcha_service.send_email(email, Some("邮箱注册验证码"), &content).await.map_err(|e| {
            ::tracing::error!(
                request_id = %request_id,
                purpose = %purpose_marker,
                error = %e,
                "Failed to enqueue registration verification email"
            );
            e
        })?;
        ::tracing::info!(
            request_id = %request_id,
            purpose = %purpose_marker,
            sid = %token_id,
            "Registration verification email enqueued"
        );
    }

    let sid = format!("{token_id}");

    let submit_url = format!("{}{}", ctx.config.server.get_public_baseurl(), submit_path);

    ::tracing::info!(
        request_id = %request_id,
        purpose = %purpose_marker,
        email = %email,
        user_id = ?session_user_id,
        registration_state_hidden = must_hide,
        sid = %sid,
        "Email verification token created"
    );

    Ok(Json(json!({
        "sid": sid,
        "submit_url": submit_url,
        "expires_in": 3600
    })))
}

/// Request body for [`submit_email_token`].
#[derive(Debug, Deserialize)]
pub struct SubmitEmailTokenBody {
    pub sid: Option<String>,
    pub client_secret: Option<String>,
    pub token: Option<String>,
}

/// See [`submit_email_token`].
pub(crate) async fn submit_email_token(
    State(ctx): State<AuthContext>,
    MatrixJson(body): MatrixJson<SubmitEmailTokenBody>,
) -> Result<Json<Value>, ApiError> {
    let sid = body.sid.as_deref().ok_or_else(|| ApiError::bad_request("Session ID (sid) is required".to_string()))?;

    let client_secret =
        body.client_secret.as_deref().ok_or_else(|| ApiError::bad_request("Client secret is required".to_string()))?;

    let token =
        body.token.as_deref().ok_or_else(|| ApiError::bad_request("Verification token is required".to_string()))?;

    let sid_int: i64 = sid.parse().map_err(|_| ApiError::bad_request("Invalid session ID format".to_string()))?;

    // 每个验证会话的失败次数上限与指数退避锁定；键绑定 client_secret 指纹，
    // 避免只知道/猜到 sid 的第三方用错误请求锁定受害者会话（DoS）。
    let lock_key = email_attempt_lock_key(sid_int, client_secret);
    let now_ms = synapse_common::current_timestamp_millis();
    if let Some(locked_until) = ctx
        .cache
        .get::<i64>(&lock_key)
        .await
        .map_err(|e| ApiError::internal_with_cause("Email verification lock lookup failed", e))?
    {
        if locked_until > now_ms {
            return Err(ApiError::rate_limited_with_retry((locked_until - now_ms).max(0) as u64));
        }
    }

    let inhibit = ctx.config.server.request_token_inhibit_3pid_errors;
    // `request_token_inhibit_3pid_errors` (default true) also hides *which*
    // session ids exist: without it, an unknown `sid` and a wrong token are
    // rejected with different messages, and `sid` is a small sequential integer,
    // so the difference is trivial to walk.
    match ctx.email_verification_service.validate_and_consume_token(sid_int, token, client_secret, inhibit).await {
        Ok(_) => {
            let fail_key = email_attempt_failure_key(sid_int, client_secret);
            ctx.cache.delete(&fail_key).await;
            ctx.cache.delete(&lock_key).await;
            Ok(Json(json!({
                "success": true
            })))
        }
        Err(error) => {
            let fail_key = email_attempt_failure_key(sid_int, client_secret);
            let failures = ctx
                .cache
                .increment_counter(&fail_key, EMAIL_LOGIN_FAILURE_TTL_SECS)
                .await
                .map_err(|e| ApiError::internal_with_cause("Email verification failure counter failed", e))?;
            let lock_ms = email_failure_backoff_ms(failures);
            let locked_until = synapse_common::current_timestamp_millis().saturating_add(lock_ms);
            let ttl_secs = (lock_ms.max(1000) / 1000) as u64;
            ctx.cache
                .set::<i64>(&lock_key, locked_until, ttl_secs)
                .await
                .map_err(|e| ApiError::internal_with_cause("Email verification lock write failed", e))?;

            if inhibit {
                Err(ApiError::bad_request("Invalid verification token".to_string()))
            } else {
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_email_code_has_sufficient_entropy() {
        let mut observed = std::collections::HashSet::new();
        for _ in 0..64 {
            let code = generate_email_registration_code().expect("OS entropy should be available");
            assert_eq!(code.len(), 12);
            assert!(code.bytes().all(|byte| byte.is_ascii_uppercase() || (b'2'..=b'7').contains(&byte)));
            observed.insert(code);
        }
        assert!(observed.len() > 60, "codes must not repeat trivially");
    }

    #[test]
    fn email_failure_backoff_grows_and_caps() {
        assert_eq!(email_failure_backoff_ms(1), 5_000);
        assert_eq!(email_failure_backoff_ms(2), 10_000);
        assert_eq!(email_failure_backoff_ms(3), 20_000);
        assert_eq!(email_failure_backoff_ms(5), 300_000);
        assert_eq!(email_failure_backoff_ms(20), 300_000);
    }

    #[test]
    fn attempt_keys_are_scoped_to_client_secret() {
        let first = email_attempt_lock_key(1, "secret-a");
        let second = email_attempt_lock_key(1, "secret-b");
        assert_ne!(first, second);
        assert!(!first.contains("secret-a"));
        assert_eq!(first, email_attempt_lock_key(1, "secret-a"));
    }
}
