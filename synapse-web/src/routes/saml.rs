use crate::routes::context::SsoContext;
use crate::routes::extractors::MatrixQuery;
use crate::routes::saml_admin;
use crate::routes::AppState;
use crate::routes::MatrixJson;
use crate::utils::ip::{effective_client_ip, PeerAddr};
use crate::utils::login_lockout::{check_login_lockout, clear_login_failures, record_login_failure};
use crate::AuthenticatedUser;
use axum::{
    extract::{RawQuery, State},
    http::{header, HeaderMap},
    response::{IntoResponse, Redirect},
    Json,
};
use serde::{Deserialize, Serialize};
use synapse_common::config::SecurityConfig;
use synapse_common::error::ApiError;
use synapse_services::saml_service::{SamlAuthOutcome, SamlAuthResponse, SamlBinding, SamlLogoutResponseMessage};

/// The `SamlLoginQuery` struct.
///
/// Accepts the Matrix SSO spec-canonical `redirectUrl` plus a `redirect_url`
/// alias for tolerance; the Rust field stays snake_case.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamlLoginQuery {
    /// The `redirect_url` field.
    #[serde(rename = "redirectUrl", alias = "redirect_url")]
    pub redirect_url: Option<String>,
}

/// The `SamlLoginBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamlLoginBody {
    /// The `redirectUrl` field.
    #[serde(rename = "redirectUrl", alias = "redirect_url")]
    pub redirect_url: Option<String>,
}

/// The `SamlLoginResponse` struct.
#[derive(Debug, Serialize)]
pub struct SamlLoginResponse {
    /// The `redirect_url` field.
    pub redirect_url: String,
}

/// The `SamlCallbackQuery` struct.
///
/// SAML 标准 POST/Redirect 绑定使用 `SAMLResponse`、`SAMLRequest` 与
/// `RelayState` 的 PascalCase 字段名（真实 IdP 回调与 SDK 均采用此形状）。
/// 保留 `saml_response`/`saml_request`/`relay_state` 作为别名以兼容既有调用。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamlCallbackQuery {
    /// The `SAMLResponse` field.
    #[serde(rename = "SAMLResponse", alias = "saml_response")]
    pub saml_response: Option<String>,
    /// The `SAMLRequest` field.
    #[serde(rename = "SAMLRequest", alias = "saml_request")]
    pub saml_request: Option<String>,
    /// The `RelayState` field.
    #[serde(rename = "RelayState", alias = "relay_state")]
    pub relay_state: Option<String>,
    /// The `SigAlg` field (HTTP-Redirect binding signature algorithm).
    #[serde(rename = "SigAlg", alias = "sig_alg")]
    pub sig_alg: Option<String>,
    /// The `Signature` field (HTTP-Redirect binding detached signature).
    #[serde(rename = "Signature", alias = "signature")]
    pub signature: Option<String>,
}

/// The `SamlCallbackBody` struct.
///
/// 与 [`SamlCallbackQuery`] 同理：标准 SAML 字段名为 PascalCase，同时保留
/// snake_case 别名以兼容历史调用方。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamlCallbackBody {
    /// The `SAMLResponse` field.
    #[serde(rename = "SAMLResponse", alias = "saml_response")]
    pub saml_response: Option<String>,
    /// The `SAMLRequest` field.
    #[serde(rename = "SAMLRequest", alias = "saml_request")]
    pub saml_request: Option<String>,
    /// The `RelayState` field.
    #[serde(rename = "RelayState", alias = "relay_state")]
    pub relay_state: Option<String>,
}

/// The `SamlAuthResult` struct.
#[derive(Debug, Serialize)]
pub struct SamlAuthResult {
    /// The `user_id` field.
    pub user_id: String,
    /// The `access_token` field.
    pub access_token: String,
    /// The `device_id` field.
    pub device_id: String,
    /// The `expires_in` field.
    pub expires_in: i64,
    /// The `refresh_token` field.
    pub refresh_token: Option<String>,
}

/// The `SamlMetadataResponse` struct.
#[derive(Debug, Serialize)]
pub struct SamlMetadataResponse {
    /// The `entity_id` field.
    pub entity_id: String,
    /// The `sso_url` field.
    pub sso_url: String,
    /// The `slo_url` field.
    pub slo_url: Option<String>,
    /// The `certificate` field.
    pub certificate: Option<String>,
}

/// See [`saml_login`].
pub async fn saml_login(
    State(ctx): State<SsoContext>,
    MatrixJson(body): MatrixJson<SamlLoginBody>,
) -> Result<impl IntoResponse, ApiError> {
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let auth_request = ctx.saml_service.get_auth_redirect(body.redirect_url.as_deref()).await?;

    Ok(Json(SamlLoginResponse { redirect_url: auth_request.redirect_url }))
}

/// See [`saml_login_redirect`].
pub async fn saml_login_redirect(
    State(ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<SamlLoginQuery>,
) -> Result<impl IntoResponse, ApiError> {
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let auth_request = ctx.saml_service.get_auth_redirect(query.redirect_url.as_deref()).await?;

    Ok(Redirect::temporary(&auth_request.redirect_url))
}

/// See [`saml_callback_post`].
pub async fn saml_callback_post(
    State(ctx): State<SsoContext>,
    MatrixJson(body): MatrixJson<SamlCallbackBody>,
) -> Result<impl IntoResponse, ApiError> {
    handle_saml_callback(&ctx, body.saml_response.as_deref(), body.relay_state.as_deref()).await
}

/// See [`saml_callback_get`].
pub async fn saml_callback_get(
    State(ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<SamlCallbackQuery>,
) -> Result<impl IntoResponse, ApiError> {
    handle_saml_callback(&ctx, query.saml_response.as_deref(), query.relay_state.as_deref()).await
}

/// The `SamlBindBody` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamlBindBody {
    /// The one-time binding token delivered in the URL fragment by the ACS redirect.
    pub token: String,
    /// The local credential challenge proving ownership of the target account.
    pub auth: SamlBindAuth,
}

/// The `SamlBindAuth` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamlBindAuth {
    /// The authentication type; only `m.login.password` is accepted.
    #[serde(rename = "type")]
    pub auth_type: String,
    /// The Matrix user identifier of the account being bound.
    pub identifier: SamlBindIdentifier,
    /// The account password.
    pub password: String,
}

/// The `SamlBindIdentifier` struct.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamlBindIdentifier {
    /// The identifier type; only `m.id.user` is accepted.
    #[serde(rename = "type")]
    pub identifier_type: String,
    /// The Matrix user id or localpart.
    pub user: String,
}

async fn handle_saml_callback(
    ctx: &SsoContext,
    saml_response: Option<&str>,
    relay_state: Option<&str>,
) -> Result<axum::response::Response, ApiError> {
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let saml_response = saml_response.ok_or_else(|| ApiError::bad_request("Missing SAML response"))?;

    match ctx.saml_service.process_auth_response(saml_response, relay_state, None, None).await? {
        SamlAuthOutcome::Authenticated(auth_result) => {
            Ok(issue_saml_login_tokens(ctx, auth_result).await?.into_response())
        }
        SamlAuthOutcome::BindingRequired { binding_url, token } => {
            // The token travels in the URL fragment: fragments are never sent to the
            // server, so the token stays out of access logs and `Referer` headers.
            let location = format!("{binding_url}#token={token}");
            Ok(Redirect::temporary(&location).into_response())
        }
    }
}

/// Confirms a pending SAML account binding with the local account password.
///
/// The one-time token comes from the `#token=` fragment that the ACS redirect put
/// on `binding_url`. Failures are indistinguishable (`M_FORBIDDEN`) whether the
/// token is unknown, expired, already consumed, bound to another user, or the
/// password is wrong — and a failed attempt does **not** consume the token, so the
/// user may retry within its TTL. Password failures are counted by
/// `user_id + client IP` through the shared login lockout.
pub(crate) async fn saml_bind(
    State(ctx): State<SsoContext>,
    peer: PeerAddr,
    headers: HeaderMap,
    MatrixJson(body): MatrixJson<SamlBindBody>,
) -> Result<impl IntoResponse, ApiError> {
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let binding_error = || ApiError::forbidden("Invalid or expired binding token");

    if body.auth.auth_type != "m.login.password" || body.auth.identifier.identifier_type != "m.id.user" {
        return Err(binding_error());
    }

    let bound_user_id = ctx.saml_service.peek_binding(&body.token).await?.ok_or_else(binding_error)?;

    let user = ctx
        .account_identity_service
        .get_user_by_identifier(&body.auth.identifier.user)
        .await?
        .ok_or_else(binding_error)?;

    if user.user_id != bound_user_id {
        return Err(binding_error());
    }

    let rate_limit = &ctx.config.rate_limit;
    let client_ip = effective_client_ip(
        &headers,
        peer.0,
        rate_limit.trust_forwarded,
        &rate_limit.ip_header_priority,
        &rate_limit.trusted_proxies,
    );

    check_login_lockout(ctx.cache.as_ref(), ctx.config.as_ref(), &client_ip, &bound_user_id).await?;

    if ctx.credential_auth.verify_user_credentials(&bound_user_id, &body.auth.password).await.is_err() {
        record_login_failure(ctx.cache.as_ref(), ctx.config.as_ref(), &client_ip, &bound_user_id).await;
        return Err(binding_error());
    }

    clear_login_failures(ctx.cache.as_ref(), &client_ip, &bound_user_id).await;

    let user_agent = headers.get(header::USER_AGENT).and_then(|value| value.to_str().ok());

    let auth_result =
        ctx.saml_service.complete_account_binding(&body.token, &bound_user_id, Some(&client_ip), user_agent).await?;

    issue_saml_login_tokens(&ctx, auth_result).await
}

/// SEC-01: SAML 是重定向式流程，没有第二因子的输入通道，无法在这里校验 TOTP。
///
/// 若部署要求管理员 MFA，这条路径就**不能**被当作"已通过 MFA"——否则 IdP 侧账号被攻破
/// 或断言配置过宽，就等于绕过了管理员的第二因子。这里选择 fail-closed：拒绝签发 token，
/// 管理员须走 `/login`（密码 + TOTP）。普通用户不受影响。
fn ensure_saml_login_allows_admin_mfa(
    security: &SecurityConfig,
    is_admin: bool,
    user_id: &str,
) -> Result<(), ApiError> {
    if !(is_admin && security.admin_mfa_required) {
        return Ok(());
    }
    ::tracing::warn!(
        target: "security_audit",
        event = "saml_admin_login_blocked_by_mfa",
        user_id = user_id,
        "Refusing to issue tokens for an admin via SAML while admin_mfa_required is enabled"
    );
    Err(ApiError::forbidden("Admin accounts requiring MFA must sign in with password and TOTP".to_string()))
}

async fn issue_saml_login_tokens(
    ctx: &SsoContext,
    auth_result: SamlAuthResponse,
) -> Result<Json<SamlAuthResult>, ApiError> {
    let user = ctx
        .account_identity_service
        .get_user_by_id(&auth_result.user_id)
        .await?
        .ok_or_else(|| ApiError::internal("User not found after SAML auth"))?;

    ensure_saml_login_allows_admin_mfa(&ctx.config.security, user.is_admin, &auth_result.user_id)?;

    let device_id = format!("SAML_{}", uuid::Uuid::new_v4().as_simple());

    let access_token = ctx.token_auth.generate_access_token(&auth_result.user_id, &device_id, user.is_admin).await?;

    let expires_in = 3600_i64;

    let refresh_token = match ctx
        .token_auth
        .generate_refresh_token(&auth_result.user_id, &device_id, &access_token)
        .await
    {
        Ok(token) => Some(token),
        Err(e) => {
            ::tracing::warn!(
                user_id = %auth_result.user_id,
                device_id = %device_id,
                error = %e,
                "Failed to generate refresh token after SAML login — access token is still valid but user will need to re-authenticate when it expires"
            );
            None
        }
    };

    Ok(Json(SamlAuthResult { user_id: auth_result.user_id, access_token, device_id, expires_in, refresh_token }))
}

/// See [`saml_logout`].
pub async fn saml_logout(
    State(ctx): State<SsoContext>,
    _auth_user: AuthenticatedUser,
) -> Result<impl IntoResponse, ApiError> {
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let mapping = ctx.saml_service.get_user_mapping(&_auth_user.user_id).await?;

    if let Some(_mapping) = mapping {
        let sessions = ctx.saml_service.get_session_by_user(&_auth_user.user_id).await?;

        if let Some(session) = sessions {
            let redirect_url =
                ctx.saml_service.initiate_logout(&session.session_id, Some("User initiated logout")).await?;

            return Ok(Json(serde_json::json!({
                "redirect_url": redirect_url
            })));
        }
    }

    Ok(Json(serde_json::json!({
        "message": "No active SAML session found"
    })))
}

/// See [`saml_logout_callback`].
pub async fn saml_logout_callback(
    State(ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<SamlCallbackQuery>,
    RawQuery(raw_query): RawQuery,
) -> Result<impl IntoResponse, ApiError> {
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let saml_response = query.saml_response.ok_or_else(|| ApiError::bad_request("Missing SAML response"))?;

    ctx.saml_service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &saml_response,
            binding: SamlBinding::Redirect,
            sig_alg: query.sig_alg.as_deref(),
            signature: query.signature.as_deref(),
            raw_query: raw_query.as_deref(),
        })
        .await?;

    Ok(Json(serde_json::json!({
        "message": "Logout successful"
    })))
}

/// See [`saml_logout_callback_post`].
///
/// HTTP-POST 绑定：`SAMLResponse` 在 JSON body 里（与 ACS 的 `saml_callback_post`
/// 同一形状），Base64 原样解码，不像 Redirect 绑定那样先 inflate。
pub async fn saml_logout_callback_post(
    State(ctx): State<SsoContext>,
    MatrixJson(body): MatrixJson<SamlCallbackBody>,
) -> Result<impl IntoResponse, ApiError> {
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let saml_response = body.saml_response.ok_or_else(|| ApiError::bad_request("Missing SAML response"))?;

    ctx.saml_service
        .process_logout_response(SamlLogoutResponseMessage {
            saml_response: &saml_response,
            binding: SamlBinding::Post,
            sig_alg: None,
            signature: None,
            raw_query: None,
        })
        .await?;

    Ok(Json(serde_json::json!({
        "message": "Logout successful"
    })))
}

/// See [`get_saml_metadata`].
pub async fn get_saml_metadata(State(ctx): State<SsoContext>) -> Result<impl IntoResponse, ApiError> {
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let metadata = ctx.saml_service.get_idp_metadata().await?;

    Ok(Json(SamlMetadataResponse {
        entity_id: metadata.entity_id,
        sso_url: metadata.sso_url,
        slo_url: metadata.slo_url,
        certificate: Some(metadata.certificate),
    }))
}

/// See [`get_sp_metadata`].
pub async fn get_sp_metadata(State(ctx): State<SsoContext>) -> Result<impl IntoResponse, ApiError> {
    if !ctx.saml_service.is_enabled() {
        return Err(ApiError::forbidden("SAML authentication is not enabled"));
    }

    let config = ctx.saml_service.get_config();
    let server_name = &ctx.server_name;

    let sp_entity_id = &config.sp_entity_id;
    let acs_url = config.get_sp_acs_url(server_name);
    let sls_url = config.get_sp_sls_url(server_name);

    let metadata = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<md:EntityDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata" entityID="{}">
    <md:SPSSODescriptor protocolSupportEnumeration="urn:oasis:names:tc:SAML:2.0:protocol">
        <md:AssertionConsumerService Binding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST"
                                      Location="{}"
                                      index="1"/>
        {}
    </md:SPSSODescriptor>
</md:EntityDescriptor>"#,
        sp_entity_id,
        acs_url,
        sls_url
            .map(|url| format!(
                r#"<md:SingleLogoutService Binding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST"
                                   Location="{}"/>"#,
                url
            ))
            .unwrap_or_default()
    );

    Ok(([(header::CONTENT_TYPE, "application/xml; charset=utf-8")], metadata))
}

/// See [`create_saml_router`].
pub fn create_saml_router(state: AppState) -> axum::Router<AppState> {
    use axum::routing::*;

    let public_routes = axum::Router::new()
        // SLO 的**发起**必须走 POST：它会生成并登记一个 IdP LogoutRequest，
        // 挂在 GET 上等于允许第三方页面用 `<img src>` / 顶层导航触发登出
        // （登出 CSRF）。浏览器跳转只发生在 IdP 一侧，SP 侧回调保持 GET。
        .route("/_matrix/client/v3/logout/saml", post(saml_logout))
        // SP 元数据把这里声明为 `SingleLogoutService` 的 Location，所以两种绑定都要接：
        // GET 走 Redirect（`SAMLResponse` 在 query 里），POST 走 POST 绑定（在 body 里）。
        // 与下面的登录 ACS 一样拆成两条 `.route()`：路由提取器只认单方法的注册形状。
        .route("/_matrix/client/v3/logout/saml/callback", get(saml_logout_callback))
        .route("/_matrix/client/v3/logout/saml/callback", post(saml_logout_callback_post))
        .route("/_matrix/client/v3/login/sso/redirect/saml", get(saml_login_redirect))
        .route("/_matrix/client/v3/login/sso/redirect/saml", post(saml_login))
        .route("/_matrix/client/v3/login/saml/callback", get(saml_callback_get))
        .route("/_matrix/client/v3/login/saml/callback", post(saml_callback_post))
        .route("/_matrix/client/v3/login/saml/bind", post(saml_bind))
        .route("/_matrix/client/v3/saml/metadata", get(get_saml_metadata))
        .route("/_matrix/client/v3/saml/sp_metadata", get(get_sp_metadata));

    let admin_routes = axum::Router::new()
        .route("/_synapse/admin/v1/saml/metadata/refresh", post(saml_admin::refresh_idp_metadata))
        .route(
            "/_synapse/admin/v1/saml/config",
            get(saml_admin::get_saml_admin_config).put(saml_admin::update_saml_admin_config),
        )
        .route("/_synapse/admin/v1/saml/mappings", get(saml_admin::list_saml_mappings_admin))
        .route(
            "/_synapse/admin/v1/saml/mapping/{name_id}",
            get(saml_admin::get_saml_mapping_admin)
                .put(saml_admin::update_saml_mapping_admin)
                .delete(saml_admin::delete_saml_mapping_admin),
        )
        .route("/_synapse/admin/v1/saml/logout", post(saml_admin::saml_logout_admin))
        .route_layer(axum::middleware::from_fn_with_state(
            <crate::routes::context::AdminContext as axum::extract::FromRef<crate::routes::AppState>>::from_ref(&state),
            crate::middleware::admin_auth_middleware,
        ));

    public_routes.merge(admin_routes).with_state(state)
}

#[cfg(test)]
mod tests {
    // reason: `tests` 模块：夹具与断言失败应当直接 panic，不是生产错误路径
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn saml_callback_body_accepts_standard_pascal_case() {
        let body: SamlCallbackBody = serde_json::from_str(r#"{"SAMLResponse":"abc","RelayState":"xyz"}"#).unwrap();
        assert_eq!(body.saml_response.as_deref(), Some("abc"));
        assert_eq!(body.relay_state.as_deref(), Some("xyz"));
        assert_eq!(body.saml_request, None);
    }

    #[test]
    fn saml_callback_body_accepts_legacy_snake_case() {
        let body: SamlCallbackBody = serde_json::from_str(r#"{"saml_response":"abc","relay_state":"xyz"}"#).unwrap();
        assert_eq!(body.saml_response.as_deref(), Some("abc"));
        assert_eq!(body.relay_state.as_deref(), Some("xyz"));
    }

    #[test]
    fn saml_callback_query_accepts_standard_pascal_case() {
        let query: SamlCallbackQuery = serde_json::from_str(r#"{"SAMLResponse":"abc"}"#).unwrap();
        assert_eq!(query.saml_response.as_deref(), Some("abc"));
    }

    #[test]
    fn saml_callback_query_accepts_legacy_snake_case() {
        let query: SamlCallbackQuery = serde_json::from_str(r#"{"saml_response":"abc","relay_state":"xyz"}"#).unwrap();
        assert_eq!(query.saml_response.as_deref(), Some("abc"));
        assert_eq!(query.relay_state.as_deref(), Some("xyz"));
    }

    #[test]
    fn saml_login_query_and_body_accept_camel_and_snake() {
        let query: SamlLoginQuery = serde_json::from_str(r#"{"redirectUrl":"https://app"}"#).unwrap();
        assert_eq!(query.redirect_url.as_deref(), Some("https://app"));

        let query_snake: SamlLoginQuery = serde_json::from_str(r#"{"redirect_url":"https://app"}"#).unwrap();
        assert_eq!(query_snake.redirect_url.as_deref(), Some("https://app"));

        let body: SamlLoginBody = serde_json::from_str(r#"{"redirectUrl":"https://app"}"#).unwrap();
        assert_eq!(body.redirect_url.as_deref(), Some("https://app"));
    }

    #[test]
    fn saml_callback_body_rejects_unknown_fields() {
        let err = serde_json::from_str::<SamlCallbackBody>(r#"{"SAMLResponse":"abc","bogus":1}"#);
        assert!(err.is_err(), "deny_unknown_fields must reject unexpected keys");
    }

    /// SEC-01：只有"管理员 + `admin_mfa_required`"这一个组合被拒绝。
    #[test]
    fn saml_login_gates_only_admin_when_admin_mfa_required() {
        let on = SecurityConfig { admin_mfa_required: true, ..Default::default() };
        let err = ensure_saml_login_allows_admin_mfa(&on, true, "@admin:test").unwrap_err();
        assert_eq!(err.kind, synapse_common::ApiErrorKind::Forbidden);
        assert!(ensure_saml_login_allows_admin_mfa(&on, false, "@alice:test").is_ok());

        let off = SecurityConfig { admin_mfa_required: false, ..Default::default() };
        assert!(ensure_saml_login_allows_admin_mfa(&off, true, "@admin:test").is_ok());
    }
}
