//! 客户端接入控制中间件（TJG-Client-Proof v1）。
//!
//! 仅在 `client_access.mode` 为 `audit`/`app_only` 时挂载；默认
//! `matrix_open` 不挂载，零每请求开销。`app_only` 下拒绝缺少有效 Proof、
//! Origin 不在白名单、设备被吊销或 Token 绑定不匹配的请求；`audit` 只记录。

use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request};
use axum::response::{IntoResponse, Response};
use synapse_common::config::ClientAccessMode;
use synapse_common::error::{ApiError, ApiErrorKind, MatrixErrorCode};
use synapse_services::client_access::ClientAccessStorage;
use synapse_services::client_access::{
    ClientAccessError, ClientAccessService, ClientProofError, ClientProofHeaders, ProofRouteKind, HEADER_INSTALL_ID,
    HEADER_KEY_ID, HEADER_NONCE, HEADER_PROOF, HEADER_PROOF_VERSION, HEADER_PUBLIC_KEY, HEADER_TIMESTAMP,
    HEADER_TOKEN_HASH,
};

use crate::routes::AppState;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |duration| duration.as_millis() as i64)
}

fn header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(name)?;
    let Ok(text) = raw.to_str() else {
        return None;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn parse_proof_headers(headers: &HeaderMap) -> ClientProofHeaders {
    ClientProofHeaders {
        version: header_value(headers, HEADER_PROOF_VERSION),
        install_id: header_value(headers, HEADER_INSTALL_ID),
        key_id: header_value(headers, HEADER_KEY_ID),
        timestamp: header_value(headers, HEADER_TIMESTAMP),
        nonce: header_value(headers, HEADER_NONCE),
        token_hash: header_value(headers, HEADER_TOKEN_HASH),
        public_key: header_value(headers, HEADER_PUBLIC_KEY),
        proof: header_value(headers, HEADER_PROOF),
    }
}

/// 委托给 handler 做 Token 绑定/解绑的上下文构建。
pub(crate) fn client_access_service(state: &AppState) -> ClientAccessService {
    let pool = (*state.services.database_pool()).clone();
    ClientAccessService::new(
        ClientAccessStorage::new(pool),
        state.cache.clone(),
        state.services.core.config.client_access.clone(),
    )
}

fn is_exempt(path: &str) -> bool {
    path == "/health"
        || path == "/_matrix/client/versions"
        || path == "/_matrix/client/v3/versions"
        || path.starts_with("/.well-known/")
        || path.starts_with("/_matrix/federation/")
        || path.starts_with("/_matrix/key/")
        || path.starts_with("/_synapse/worker/")
}

fn proof_route_kind(method: &Method, path: &str) -> ProofRouteKind {
    if method == Method::POST && path.ends_with("/refresh") {
        return ProofRouteKind::Refresh;
    }
    let anonymous = matches!(
        path,
        "/_matrix/client/v3/login"
            | "/_matrix/client/r0/login"
            | "/_matrix/client/v3/register"
            | "/_matrix/client/r0/register"
            | "/_matrix/client/v3/register/available"
            | "/_matrix/client/r0/register/available"
            | "/_matrix/client/v3/register/email/requestToken"
            | "/_matrix/client/r0/register/email/requestToken"
            | "/_matrix/client/v3/register/email/submitToken"
            | "/_matrix/client/r0/register/email/submitToken"
            | "/_matrix/client/v3/account/password"
            | "/_matrix/client/r0/account/password"
            | "/_matrix/client/v3/account/password/email/requestToken"
            | "/_matrix/client/r0/account/password/email/requestToken"
            | "/_matrix/client/v3/account/password/email/submitToken"
            | "/_matrix/client/r0/account/password/email/submitToken"
            | "/_synapse/admin/v1/register"
            | "/_synapse/admin/v1/register/nonce"
    );
    if anonymous {
        ProofRouteKind::Anonymous
    } else {
        ProofRouteKind::Access
    }
}

fn is_browser_fallback_path(path: &str) -> bool {
    path == "/_matrix/static/client/login/"
        || path == "/_matrix/static/client/login"
        || path.starts_with("/_matrix/static/client/login/")
        || (path.starts_with("/_matrix/client/") && path.ends_with("/fallback/web"))
}

fn origin_allowed(state: &AppState, headers: &HeaderMap) -> bool {
    let origin = match headers.get(axum::http::header::ORIGIN).map(|v| v.to_str()) {
        Some(Ok(value)) => value,
        _ => return true,
    };
    let normalized = origin.trim().trim_end_matches('/').to_ascii_lowercase();
    state
        .services
        .core
        .config
        .client_access
        .allowed_client_origins
        .iter()
        .any(|allowed| allowed.trim().trim_end_matches('/').to_ascii_lowercase() == normalized)
}

pub(crate) fn matrix_code_for(error: &ClientProofError) -> MatrixErrorCode {
    match error {
        ClientProofError::ProofRequired(_) => MatrixErrorCode::ClientProofRequired,
        ClientProofError::Replay => MatrixErrorCode::ClientProofReplay,
        ClientProofError::Forbidden(_) => MatrixErrorCode::ClientForbidden,
        ClientProofError::Revoked => MatrixErrorCode::ClientRevoked,
        ClientProofError::AttestationRequired => MatrixErrorCode::ClientAttestationRequired,
        ClientProofError::BindingMismatch => MatrixErrorCode::ClientBindingMismatch,
    }
}

/// 将服务层错误转换为统一的 Matrix `ApiError`。
pub(crate) fn client_access_api_error(error: ClientAccessError) -> ApiError {
    match error {
        ClientAccessError::Proof(proof_error) => {
            let kind =
                if proof_error.status_code() == 401 { ApiErrorKind::Unauthorized } else { ApiErrorKind::Forbidden };
            ApiError { kind, code: matrix_code_for(&proof_error), message: proof_error.message(), cause: None }
        }
        ClientAccessError::Internal(message) => ApiError::internal(message),
    }
}

fn error_response(error: ClientAccessError) -> Response {
    client_access_api_error(error).into_response()
}

fn mode_label(mode: ClientAccessMode) -> &'static str {
    match mode {
        ClientAccessMode::MatrixOpen => "matrix_open",
        ClientAccessMode::Audit => "audit",
        ClientAccessMode::AppOnly => "app_only",
    }
}

fn record_rejection(mode: ClientAccessMode, reason: &str) {
    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
        metrics.record_client_access_rejection(mode_label(mode), reason);
    }
}

/// 客户端 Proof 校验中间件。
pub async fn client_access_middleware(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: axum::middleware::Next,
) -> Response {
    let path = request.uri().path().to_string();
    if is_exempt(&path) {
        return next.run(request).await;
    }

    let mode = state.services.core.config.client_access.mode;
    let enforce = mode == ClientAccessMode::AppOnly;
    let headers = parse_proof_headers(request.headers());
    let install_id = headers.install_id.as_deref().unwrap_or("");
    if enforce && is_browser_fallback_path(&path) {
        record_rejection(mode, "browser_fallback");
        let error = ClientAccessError::Proof(ClientProofError::Forbidden(
            "browser fallback pages are disabled in app_only mode".to_string(),
        ));
        tracing::warn!(
            mode = %mode_label(mode),
            install_id = %install_id,
            reason = "browser_fallback",
            path = %path,
            "client access rejected"
        );
        return error_response(error);
    }
    let method = request.method().clone();
    let path_with_query =
        request.uri().path_and_query().map_or_else(|| path.clone(), |value| value.as_str().to_string());

    if !origin_allowed(&state, request.headers()) {
        record_rejection(mode, "origin_not_allowed");
        let error = ClientAccessError::Proof(ClientProofError::Forbidden(
            "origin is not in client_access.allowed_client_origins".to_string(),
        ));
        if enforce {
            tracing::warn!(
                mode = %mode_label(mode),
                install_id = %install_id,
                reason = "origin_not_allowed",
                method = %method,
                path = %path,
                "client access rejected"
            );
            return error_response(error);
        }
        tracing::warn!(
            mode = %mode_label(mode),
            install_id = %install_id,
            reason = "origin_not_allowed",
            code = %error_code(&error),
            method = %method,
            path = %path,
            "client access rejected (audit mode)"
        );
        return next.run(request).await;
    }

    let route_kind = proof_route_kind(&method, &path);
    let uri = request.uri().to_string();
    let access_token = crate::middleware::extract_token(request.headers(), &uri);
    let service = client_access_service(&state);

    let verification_started = std::time::Instant::now();
    let verification = service
        .verify_request(&headers, route_kind, method.as_str(), &path_with_query, access_token.as_deref(), now_ms())
        .await;
    let verification_ms = verification_started.elapsed().as_secs_f64() * 1000.0;
    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
        metrics.record_client_access_proof_verification(verification_ms);
    }

    match verification {
        Ok(context) => {
            request.extensions_mut().insert(context);
            next.run(request).await
        }
        Err(error) => {
            let reason = error_code(&error);
            record_rejection(mode, reason);
            if enforce {
                tracing::warn!(
                    mode = %mode_label(mode),
                    install_id = %install_id,
                    reason = %reason,
                    method = %method,
                    path = %path,
                    error = %error_text(&error),
                    "client access rejected"
                );
                error_response(error)
            } else {
                tracing::warn!(
                    mode = %mode_label(mode),
                    install_id = %install_id,
                    reason = %reason,
                    code = %reason,
                    method = %method,
                    path = %path,
                    error = %error_text(&error),
                    "client access rejected (audit mode)"
                );
                next.run(request).await
            }
        }
    }
}

fn error_code(error: &ClientAccessError) -> &'static str {
    match error {
        ClientAccessError::Proof(proof) => proof.code(),
        ClientAccessError::Internal(_) => "M_UNKNOWN",
    }
}

fn error_text(error: &ClientAccessError) -> String {
    match error {
        ClientAccessError::Proof(proof) => proof.message(),
        ClientAccessError::Internal(message) => message.clone(),
    }
}
