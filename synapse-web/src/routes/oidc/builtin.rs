// Built-in OIDC Provider endpoints: login, JWKS, and OpenID Discovery.

use crate::routes::context::SsoContext;
#[cfg(feature = "builtin-oidc")]
use crate::routes::MatrixJson;
#[cfg(feature = "builtin-oidc")]
use crate::utils::ip::{effective_client_ip, PeerAddr};
#[cfg(feature = "builtin-oidc")]
use crate::utils::login_lockout::{check_login_lockout, clear_login_failures, record_login_failure};
use axum::extract::State;
#[cfg(feature = "builtin-oidc")]
use axum::http::HeaderMap;
use axum::Json;
use serde::Serialize;
use synapse_common::error::ApiError;

/// OpenID Connect Discovery document
#[derive(Debug, Serialize)]
pub(crate) struct OpenIdDiscovery {
    /// The `issuer` field.
    pub issuer: String,
    /// The `authorization_endpoint` field.
    pub authorization_endpoint: String,
    /// The `token_endpoint` field.
    pub token_endpoint: String,
    /// The `userinfo_endpoint` field.
    pub userinfo_endpoint: String,
    /// The `jwks_uri` field.
    pub jwks_uri: String,
    /// The `registration_endpoint` field.
    pub registration_endpoint: Option<String>,
    /// The `revocation_endpoint` field.
    pub revocation_endpoint: Option<String>,
    /// The `end_session_endpoint` field.
    pub end_session_endpoint: Option<String>,
    /// The `scopes_supported` field.
    pub scopes_supported: Vec<String>,
    /// The `response_types_supported` field.
    pub response_types_supported: Vec<String>,
    /// The `response_modes_supported` field.
    pub response_modes_supported: Vec<String>,
    /// The `grant_types_supported` field.
    pub grant_types_supported: Vec<String>,
    /// The `token_endpoint_auth_methods_supported` field.
    pub token_endpoint_auth_methods_supported: Vec<String>,
    /// The `claims_supported` field.
    pub claims_supported: Vec<String>,
    /// The `ui_locales_supported` field.
    pub ui_locales_supported: Vec<String>,
    /// The `subject_types_supported` field.
    pub subject_types_supported: Vec<String>,
    /// The `id_token_signing_alg_values_supported` field.
    pub id_token_signing_alg_values_supported: Vec<String>,
    /// The `code_challenge_methods_supported` field.
    pub code_challenge_methods_supported: Vec<String>,
}

/// See [`builtin_oidc_login`].
#[cfg(feature = "builtin-oidc")]
pub(crate) async fn builtin_oidc_login(
    State(ctx): State<SsoContext>,
    peer: PeerAddr,
    headers: HeaderMap,
    MatrixJson(body): MatrixJson<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use synapse_services::builtin_oidc_provider::AuthorizeRequest;

    let provider = ctx
        .builtin_oidc_provider
        .as_ref()
        .ok_or_else(|| ApiError::bad_request("Builtin OIDC provider is not enabled".to_string()))?;

    let client_id = body.get("client_id").and_then(|v| v.as_str()).unwrap_or_default();
    if client_id.is_empty() {
        return Err(ApiError::bad_request("Missing or empty 'client_id' parameter".to_string()));
    }
    let redirect_uri = body.get("redirect_uri").and_then(|v| v.as_str()).unwrap_or_default();
    if redirect_uri.is_empty() {
        return Err(ApiError::bad_request("Missing or empty 'redirect_uri' parameter".to_string()));
    }
    let scope = body.get("scope").and_then(|v| v.as_str()).unwrap_or("openid");
    let state_str = body.get("state").and_then(|v| v.as_str()).unwrap_or_default();
    let nonce = body.get("nonce").and_then(|v| v.as_str());
    let code_verifier = body.get("code_verifier").and_then(|v| v.as_str());
    let username = body.get("username").and_then(|v| v.as_str()).unwrap_or_default();
    let password = body.get("password").and_then(|v| v.as_str()).unwrap_or_default();

    // WEB-06: 内置 OIDC 登录是第二个「校验本地口令」的公开入口，此前完全没有
    // 登录锁定 —— 只要知道用户名就能无限次在线猜密码。这里复用 /login 的同一套
    // 计数口径（按可信代理解析出的客户端 IP + 用户名）。内置 provider 的用户来自
    // 独立配置、不是 Matrix 账号，因此没有管理员 MFA 一说。
    let rate_limit = &ctx.config.rate_limit;
    let client_ip = effective_client_ip(
        &headers,
        peer.0,
        rate_limit.trust_forwarded,
        &rate_limit.ip_header_priority,
        &rate_limit.trusted_proxies,
    );
    check_login_lockout(ctx.cache.as_ref(), ctx.config.as_ref(), &client_ip, username).await?;

    let code = match provider
        .authorize(AuthorizeRequest {
            client_id: client_id.to_string(),
            redirect_uri: redirect_uri.to_string(),
            scope: scope.to_string(),
            state: state_str.to_string(),
            nonce: nonce.map(String::from),
            code_verifier: code_verifier.map(String::from),
            username: username.to_string(),
            password: password.to_string(),
        })
        .await
    {
        Ok(code) => {
            clear_login_failures(ctx.cache.as_ref(), &client_ip, username).await;
            code
        }
        Err(e) => {
            record_login_failure(ctx.cache.as_ref(), ctx.config.as_ref(), &client_ip, username).await;
            return Err(ApiError::unauthorized(format!("Authorization failed: {}", e)));
        }
    };

    Ok(Json(serde_json::json!({ "code": code })))
}

/// See [`jwks`].
#[cfg(feature = "builtin-oidc")]
pub(crate) async fn jwks(State(ctx): State<SsoContext>) -> Result<Json<serde_json::Value>, ApiError> {
    if let Some(provider) = &ctx.builtin_oidc_provider {
        let jwks = provider.get_jwks()?;
        return Ok(Json(
            serde_json::to_value(jwks).map_err(|e| ApiError::internal_with_cause("Failed to serialize JWKS", e))?,
        ));
    }
    Err(ApiError::bad_request("Builtin OIDC provider is not enabled".to_string()))
}

/// JWKS fallback endpoint — returns an empty JWKS set when OIDC is not enabled
pub(crate) async fn jwks_fallback(State(_ctx): State<SsoContext>) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(serde_json::json!({
        "keys": []
    })))
}

/// OpenID Connect Server Discovery
// reason: axum handler 必须保持 `async fn` 才能满足 `Handler`/路由约束，函数体无 `await` 不代表可以去掉 `async`
#[allow(clippy::unused_async)]
pub(crate) async fn openid_discovery(State(ctx): State<SsoContext>) -> Result<Json<OpenIdDiscovery>, ApiError> {
    // If built-in OIDC Provider is enabled, use its discovery document
    #[cfg(feature = "builtin-oidc")]
    if let Some(provider) = &ctx.builtin_oidc_provider {
        let doc = provider.get_discovery_document();
        return Ok(Json(OpenIdDiscovery {
            issuer: doc.issuer,
            authorization_endpoint: doc.authorization_endpoint,
            token_endpoint: doc.token_endpoint,
            userinfo_endpoint: doc.userinfo_endpoint,
            jwks_uri: doc.jwks_uri,
            registration_endpoint: doc.registration_endpoint,
            revocation_endpoint: doc.revocation_endpoint,
            end_session_endpoint: doc.end_session_endpoint,
            scopes_supported: doc.scopes_supported,
            response_types_supported: doc.response_types_supported,
            response_modes_supported: vec!["query".to_string(), "fragment".to_string()],
            grant_types_supported: vec!["authorization_code".to_string(), "refresh_token".to_string()],
            token_endpoint_auth_methods_supported: doc.token_endpoint_auth_methods_supported,
            claims_supported: doc.claims_supported,
            ui_locales_supported: vec!["en".to_string()],
            subject_types_supported: doc.subject_types_supported,
            id_token_signing_alg_values_supported: doc.id_token_signing_alg_values_supported,
            code_challenge_methods_supported: doc.code_challenge_methods_supported,
        }));
    }

    let issuer = ctx.config.server.get_public_baseurl();
    let oidc_config = &ctx.config.oidc;

    Ok(Json(OpenIdDiscovery {
        issuer: issuer.clone(),
        authorization_endpoint: format!("{issuer}/_matrix/client/v3/oidc/authorize"),
        token_endpoint: format!("{issuer}/_matrix/client/v3/oidc/token"),
        userinfo_endpoint: format!("{issuer}/_matrix/client/v3/oidc/userinfo"),
        jwks_uri: format!("{issuer}/.well-known/jwks.json"),
        registration_endpoint: oidc_config.registration_endpoint.clone(),
        revocation_endpoint: Some(format!("{issuer}/_matrix/client/v3/oidc/revoke")),
        end_session_endpoint: Some(format!("{issuer}/_matrix/client/v3/oidc/logout")),
        scopes_supported: vec!["openid".to_string(), "profile".to_string(), "email".to_string()],
        response_types_supported: vec!["code".to_string()],
        response_modes_supported: vec!["query".to_string(), "fragment".to_string()],
        grant_types_supported: vec!["authorization_code".to_string(), "refresh_token".to_string()],
        token_endpoint_auth_methods_supported: vec!["none".to_string()],
        claims_supported: vec!["sub".to_string(), "name".to_string(), "picture".to_string(), "email".to_string()],
        ui_locales_supported: vec!["en".to_string()],
        subject_types_supported: vec!["public".to_string()],
        id_token_signing_alg_values_supported: vec!["RS256".to_string()],
        code_challenge_methods_supported: vec!["S256".to_string()],
    }))
}

/// Convenience alias — delegates to `openid_discovery`
pub(crate) async fn get_openid_configuration(State(ctx): State<SsoContext>) -> Result<Json<OpenIdDiscovery>, ApiError> {
    openid_discovery(State(ctx)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_openid_discovery() {
        let discovery = OpenIdDiscovery {
            issuer: "https://example.com".to_string(),
            authorization_endpoint: "https://example.com/_matrix/client/v3/oidc/authorize".to_string(),
            token_endpoint: "https://example.com/_matrix/client/v3/oidc/token".to_string(),
            userinfo_endpoint: "https://example.com/_matrix/client/v3/oidc/userinfo".to_string(),
            jwks_uri: "https://example.com/.well-known/jwks.json".to_string(),
            registration_endpoint: None,
            revocation_endpoint: None,
            end_session_endpoint: None,
            scopes_supported: vec!["openid".to_string()],
            response_types_supported: vec!["code".to_string()],
            response_modes_supported: vec!["query".to_string()],
            grant_types_supported: vec!["authorization_code".to_string()],
            token_endpoint_auth_methods_supported: vec!["client_secret_basic".to_string()],
            claims_supported: vec!["sub".to_string()],
            ui_locales_supported: vec!["en".to_string()],
            subject_types_supported: vec!["public".to_string()],
            id_token_signing_alg_values_supported: vec!["RS256".to_string()],
            code_challenge_methods_supported: vec!["S256".to_string()],
        };

        assert_eq!(discovery.issuer, "https://example.com");
    }
}
