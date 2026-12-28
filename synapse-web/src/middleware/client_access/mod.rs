//! 客户端接入控制中间件（TJG-Client-Proof v1）。
//!
//! 仅在 `client_access.mode` 为 `audit`/`app_only` 时挂载；默认
//! `matrix_open` 不挂载，零每请求开销。`app_only` 下拒绝缺少有效 Proof、
//! Origin 不在白名单、设备被吊销或 Token 绑定不匹配的请求；`audit` 只记录。
//!
//! 子模块职责（CS-02）：
//! - [`proof`]：Proof 头解析、路由豁免 / 回退判定与错误码映射；
//! - [`origin`]：请求来源（`Origin`）白名单校验；
//! - [`nonce`]：防重放 nonce 头格式前置校验；
//! - [`binding`]：Token 绑定上下文构建与路由语义分类；
//! - [`tests`]：中间件自身独立单测。

mod binding;
mod mtls;
mod nonce;
mod origin;
mod proof;
#[cfg(test)]
mod tests;

use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::State;
use axum::http::Request;
use axum::response::{IntoResponse, Response};
use synapse_common::config::{ClientAccessMode, MtlsMode};
use synapse_services::client_access::{ClientAccessError, ClientProofError};

pub(crate) use binding::client_access_service;
pub(crate) use proof::client_access_api_error;

use crate::routes::AppState;
use binding::{proof_route_kind, request_token};
use mtls::{mobile_proof_platform, mtls_rejection, mtls_status, MtlsStatus};
use nonce::validate_nonce_header;
use origin::origin_allowed;
use proof::{error_code, error_text, is_browser_fallback_path, is_exempt, parse_proof_headers};

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |duration| duration.as_millis() as i64)
}

/// 为客户端 Proof 相关响应附加服务端时间戳，供客户端在重试前校准时钟（F-07）。
fn with_server_time_header(mut response: Response) -> Response {
    match axum::http::HeaderValue::from_str(&now_ms().to_string()) {
        Ok(value) => {
            response.headers_mut().insert("x-tjg-server-time", value);
        }
        Err(error) => tracing::warn!(%error, "failed to encode x-tjg-server-time header"),
    }
    response
}

fn error_response(error: ClientAccessError) -> Response {
    with_server_time_header(client_access_api_error(error).into_response())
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

    let client_access = &state.services.core.config.client_access;
    let mode = client_access.mode;
    let enforce = mode == ClientAccessMode::AppOnly;
    let mtls_mode = client_access.effective_mtls_mode();
    if mtls_mode != MtlsMode::Off {
        let peer = request.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|info| info.0);
        let status = mtls_status(client_access, request.headers(), peer);
        if let Some((reason, message)) = mtls_rejection(mtls_mode, status) {
            if status == MtlsStatus::Missing && mobile_proof_platform(request.headers()) {
                tracing::debug!(
                    mode = %mode_label(mode),
                    path = %path,
                    "mobile client without mTLS certificate; deferring to client proof"
                );
            } else {
                record_rejection(mode, reason);
                tracing::warn!(
                    mode = %mode_label(mode),
                    reason,
                    path = %path,
                    "client access rejected"
                );
                if enforce {
                    let error = ClientAccessError::Proof(ClientProofError::Forbidden(message.to_string()));
                    return error_response(error);
                }
            }
        }
    }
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

    let client_access_config = &state.services.core.config.client_access;
    let allowed_origins = &client_access_config.allowed_client_origins;
    if !origin_allowed(allowed_origins, request.headers(), client_access_config.require_origin) {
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
        return with_server_time_header(next.run(request).await);
    }

    let route_kind = proof_route_kind(&method, &path);
    let uri = request.uri().to_string();
    let access_token = request_token(request.headers(), &uri);

    let service = client_access_service(&state);

    let verification_started = std::time::Instant::now();
    let verification = match validate_nonce_header(headers.nonce.as_deref()) {
        Ok(()) => {
            service
                .verify_request(
                    &headers,
                    route_kind,
                    method.as_str(),
                    &path_with_query,
                    access_token.as_deref(),
                    now_ms(),
                )
                .await
        }
        Err(proof_error) => Err(ClientAccessError::Proof(proof_error)),
    };
    let verification_ms = verification_started.elapsed().as_secs_f64() * 1000.0;
    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
        metrics.record_client_access_proof_verification(verification_ms);
    }

    match verification {
        Ok(context) => {
            request.extensions_mut().insert(context);
            with_server_time_header(next.run(request).await)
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
                with_server_time_header(next.run(request).await)
            }
        }
    }
}
