//! 认证流程中的客户端设备绑定与清理辅助。
//!
//! 只有当请求经过 Proof 中间件且校验通过（extensions 中有
//! [`ClientProofContext`]）时才写入绑定；默认 `matrix_open` 下无上下文，
//! 所有函数都是 no-op。

use axum::http::HeaderMap;
use synapse_common::config::ClientAccessMode;
use synapse_common::error::ApiError;
use synapse_services::client_access::{
    ClientAccessError, ClientAccessService, ClientAccessStorage, ClientProofContext,
};

use crate::middleware::client_access::client_access_api_error;
use crate::routes::AppState;

pub(crate) fn service(state: &AppState) -> ClientAccessService {
    let pool = (*state.services.database_pool()).clone();
    ClientAccessService::new(
        ClientAccessStorage::new(pool),
        state.cache.clone(),
        state.services.core.config.client_access.clone(),
    )
}

fn header_or_unknown(headers: &HeaderMap, name: &str) -> String {
    let Some(raw) = headers.get(name) else {
        return "unknown".to_string();
    };
    let Ok(text) = raw.to_str() else {
        return "unknown".to_string();
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

fn platform_and_version(headers: &HeaderMap) -> (String, String) {
    (header_or_unknown(headers, "x-tjg-platform"), header_or_unknown(headers, "x-tjg-app-version"))
}

/// 请求关联 ID（优先 `Idempotency-Key` / `X-Request-Id`，缺失时生成）。
pub(crate) fn audit_request_id(headers: &HeaderMap) -> String {
    crate::utils::auth::resolve_request_id(headers)
}

/// 结构化审计用 `install_id`：Proof 上下文优先，其次请求头，缺失记为 `unknown`。
pub(crate) fn audit_install_id(proof: Option<&ClientProofContext>, headers: &HeaderMap) -> String {
    proof.map_or_else(|| header_or_unknown(headers, "x-tjg-install-id"), |context| context.install_id.clone())
}

/// 当前生效的 `token_signing` kid（未配置时为 `none`），用于结构化审计日志。
pub(crate) fn signing_kid_for_audit() -> String {
    synapse_common::auth_secrets_runtime::token_signing_active_kid().unwrap_or_else(|| "none".to_string())
}

/// 统一输出包含 `request_id` / `user_id` / `install_id` / `kid` 的结构化安全审计日志。
///
/// 仅记录标识与事件元数据，不记录密钥明文与明文 Token。
pub(crate) fn log_security_audit(
    event: &str,
    request_id: &str,
    user_id: &str,
    install_id: &str,
    kid: &str,
    details: &str,
) {
    let kid = if kid.is_empty() { "none" } else { kid };
    tracing::info!(
        target: "security_audit",
        event = %event,
        request_id = %request_id,
        user_id = %user_id,
        install_id = %install_id,
        kid = %kid,
        details = %details,
        "security audit event"
    );
}

fn audit_or_error(state: &AppState, context: &str, error: ClientAccessError) -> Result<(), ApiError> {
    if state.services.core.config.client_access.mode == ClientAccessMode::AppOnly {
        return Err(client_access_api_error(error));
    }
    tracing::warn!(%context, error = ?error, "client access binding step failed (non-enforcing mode)");
    Ok(())
}

/// 登录/注册成功后：写入或更新安装记录并绑定新签发的 Token。
pub(crate) async fn bind_new_session_tokens(
    state: &AppState,
    proof: Option<&ClientProofContext>,
    headers: &HeaderMap,
    user_id: &str,
    tokens: &[(&str, &str)],
) -> Result<(), ApiError> {
    let Some(proof) = proof else {
        return Ok(());
    };
    let service = service(state);
    let (platform, app_version) = platform_and_version(headers);
    match service.bind_issued_tokens(proof, user_id, &platform, &app_version, tokens).await {
        Ok(()) => Ok(()),
        Err(error) => audit_or_error(state, "bind_new_session_tokens", error),
    }
}

/// Refresh 轮换后：沿用已有安装归属绑定新 Token，并清理旧 refresh token 绑定。
pub(crate) async fn rebind_refreshed_tokens(
    state: &AppState,
    proof: Option<&ClientProofContext>,
    headers: &HeaderMap,
    old_refresh_token: &str,
    tokens: &[(&str, &str)],
) -> Result<(), ApiError> {
    let Some(proof) = proof else {
        return Ok(());
    };
    let service = service(state);
    let (platform, app_version) = platform_and_version(headers);
    if let Err(error) = service.bind_refreshed_tokens(proof, &platform, &app_version, tokens).await {
        audit_or_error(state, "bind_refreshed_tokens", error)?;
        return Ok(());
    }
    if let Err(error) = service.unbind_token(old_refresh_token).await {
        tracing::warn!(?error, "清理旧 refresh token 绑定失败（不影响新 Token 使用）");
    }
    Ok(())
}

/// 单设备登出时清理 access token 绑定。
pub(crate) async fn unbind_access_token_best_effort(state: &AppState, access_token: &str) {
    if state.services.core.config.client_access.mode == ClientAccessMode::MatrixOpen {
        return;
    }
    if let Err(error) = service(state).unbind_token(access_token).await {
        tracing::warn!(?error, "清理 access token 客户端绑定失败");
    }
}

/// 全量登出时清理该用户全部 Token 绑定。
pub(crate) async fn clear_user_token_bindings_best_effort(state: &AppState, user_id: &str) {
    if state.services.core.config.client_access.mode == ClientAccessMode::MatrixOpen {
        return;
    }
    if let Err(error) = service(state).clear_user_bindings(user_id).await {
        tracing::warn!(?error, user_id = %user_id, "清理用户客户端绑定失败");
    }
}
