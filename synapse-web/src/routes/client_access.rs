//! 认证流程中的客户端设备绑定与清理辅助。
//!
//! 只有当请求经过 Proof 中间件且校验通过（extensions 中有
//! [`ClientProofContext`]）时才写入绑定；默认 `matrix_open` 下无上下文，
//! 所有函数都是 no-op。

use axum::http::HeaderMap;
use synapse_common::config::ClientAccessMode;
use synapse_common::error::ApiError;
use synapse_services::client_access::{
    ClientAccessService, ClientAccessStorage, ClientBindingMetadata, ClientProofContext,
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

/// 归一化 `X-Tjg-Key-Backing` 上报值，未知值按 `unknown` 处理。
fn normalized_key_backing(value: &str) -> &'static str {
    match value.trim().to_ascii_lowercase().as_str() {
        "hardware" | "os_keystore" | "secure_enclave" | "android_keystore" | "keychain" | "strongbox" => "hardware",
        "software" | "memory" | "file" => "software",
        _ => "unknown",
    }
}

/// 记录设备密钥 backing 上报指标与结构化审计日志；软件密钥降级显式告警。
fn audit_key_backing(headers: &HeaderMap, proof: &ClientProofContext, user_id: &str, event: &str) {
    let backing = normalized_key_backing(&header_or_unknown(headers, "x-tjg-key-backing"));
    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
        metrics.record_client_access_key_backing(backing);
    }
    let request_id = audit_request_id(headers);
    let platform = header_or_unknown(headers, "x-tjg-platform");
    let details = serde_json::json!({
        "key_backing": backing,
        "platform": platform,
        "key_id": proof.key_id,
    })
    .to_string();
    log_security_audit(event, &request_id, user_id, &proof.install_id, &signing_kid_for_audit(), &details);
    if backing == "software" {
        tracing::warn!(
            target: "security_audit",
            user_id = %user_id,
            install_id = %proof.install_id,
            key_id = %proof.key_id,
            "Client device key reported software backing instead of hardware/OS keystore"
        );
    }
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

fn is_enforcing(state: &AppState) -> bool {
    state.services.core.config.client_access.mode == ClientAccessMode::AppOnly
}

/// 绑定失败时补偿撤销刚签发的 Token，避免留下无绑定的孤儿会话。
async fn revoke_issued_tokens_best_effort(state: &AppState, tokens: &[(&str, &str)]) {
    for (raw_token, kind) in tokens {
        let result = if *kind == "refresh" {
            state.services.core.token_auth.revoke_refresh_token(raw_token).await
        } else {
            state.services.core.token_auth.logout(raw_token, None).await
        };
        if let Err(error) = result {
            tracing::warn!(?error, kind = %kind, "补偿撤销孤儿 token 失败");
        }
    }
}

/// 登录/注册成功后：写入或更新安装记录并绑定新签发的 Token。
///
/// `device_id` 记录到绑定行，供单设备登出/设备删除/改密按设备精确清理；
/// 绑定失败时在 `app_only` 下会补偿撤销刚签发的 Token。
pub(crate) async fn bind_new_session_tokens(
    state: &AppState,
    proof: Option<&ClientProofContext>,
    headers: &HeaderMap,
    user_id: &str,
    device_id: &str,
    tokens: &[(&str, &str)],
) -> Result<(), ApiError> {
    let Some(proof) = proof else {
        return Ok(());
    };
    let service = service(state);
    audit_key_backing(headers, proof, user_id, "client_key_backing");
    let (platform, app_version) = platform_and_version(headers);
    let metadata = ClientBindingMetadata { platform: &platform, app_version: &app_version };
    if let Err(error) = service.bind_issued_tokens(proof, user_id, device_id, metadata, tokens).await {
        if is_enforcing(state) {
            revoke_issued_tokens_best_effort(state, tokens).await;
            return Err(client_access_api_error(error));
        }
        tracing::warn!(context = "bind_new_session_tokens", error = ?error, "client access binding step failed (non-enforcing mode)");
    }
    Ok(())
}

/// Refresh 轮换后：按当前会话所属用户绑定新 Token，并清理旧 refresh token 绑定。
///
/// 绑定失败时在 `app_only` 下补偿撤销刚签发的新 Token 并清理旧绑定。
#[allow(clippy::too_many_arguments)] // 路由层上下文与 Token 列表平铺更直观，拆结构体需额外生命周期标注
pub(crate) async fn rebind_refreshed_tokens(
    state: &AppState,
    proof: Option<&ClientProofContext>,
    headers: &HeaderMap,
    user_id: &str,
    device_id: &str,
    old_refresh_token: &str,
    tokens: &[(&str, &str)],
) -> Result<(), ApiError> {
    let Some(proof) = proof else {
        return Ok(());
    };
    let service = service(state);
    audit_key_backing(headers, proof, user_id, "client_key_backing_refresh");
    let (platform, app_version) = platform_and_version(headers);
    if let Err(error) = service.bind_refreshed_tokens(proof, user_id, device_id, &platform, &app_version, tokens).await
    {
        if is_enforcing(state) {
            revoke_issued_tokens_best_effort(state, tokens).await;
            if let Err(cleanup_error) = service.unbind_token(old_refresh_token).await {
                tracing::warn!(?cleanup_error, "清理旧 refresh token 绑定失败");
            }
            return Err(client_access_api_error(error));
        }
        tracing::warn!(context = "bind_refreshed_tokens", error = ?error, "client access binding step failed (non-enforcing mode)");
        if let Err(cleanup_error) = service.unbind_token(old_refresh_token).await {
            tracing::warn!(?cleanup_error, "清理旧 refresh token 绑定失败");
        }
        return Ok(());
    }
    if let Err(error) = service.unbind_token(old_refresh_token).await {
        tracing::warn!(?error, "清理旧 refresh token 绑定失败（不影响新 Token 使用）");
    }
    Ok(())
}

/// 单设备登出（无 device_id 兜底）时清理 access token 绑定。
pub(crate) async fn unbind_access_token_best_effort(state: &AppState, access_token: &str) {
    if let Err(error) = service(state).unbind_token(access_token).await {
        tracing::warn!(?error, "清理 access token 客户端绑定失败");
    }
}

/// 单设备登出/设备删除时清理该设备上的全部 Token 绑定（含 refresh token）。
///
/// 清理不再受当前 `client_access.mode` 门控：回滚到 `matrix_open` 后仍需回收旧绑定。
pub(crate) async fn clear_device_token_bindings_best_effort(state: &AppState, user_id: &str, device_id: &str) {
    if let Err(error) = service(state).clear_device_bindings(user_id, device_id).await {
        tracing::warn!(?error, user_id = %user_id, device_id = %device_id, "清理设备客户端绑定失败");
    }
}

/// 全量登出/停用/删除时清理该用户全部 Token 绑定。
///
/// 清理不再受当前 `client_access.mode` 门控：回滚到 `matrix_open` 后仍需回收旧绑定。
pub(crate) async fn clear_user_token_bindings_best_effort(state: &AppState, user_id: &str) {
    if let Err(error) = service(state).clear_user_bindings(user_id).await {
        tracing::warn!(?error, user_id = %user_id, "清理用户客户端绑定失败");
    }
}

/// 改密保留当前设备会话时清理该用户其他设备的绑定（含当前设备的旧绑定保留）。
pub(crate) async fn clear_user_token_bindings_except_device_best_effort(
    state: &AppState,
    user_id: &str,
    keep_device_id: &str,
) {
    if let Err(error) = service(state).clear_user_bindings_except_device(user_id, keep_device_id).await {
        tracing::warn!(
            ?error,
            user_id = %user_id,
            device_id = %keep_device_id,
            "清理用户其他设备客户端绑定失败"
        );
    }
}
