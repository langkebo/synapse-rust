//! 可选应用证明（Play Integrity / App Attest / DeviceCheck）验证调用。

use std::time::Duration;

use futures::StreamExt;
use synapse_cache::CacheManager;
use synapse_common::config::ClientAccessConfig;

use super::{sha256_hex, ClientAccessError, ClientProofError};

const ATTESTATION_CACHE_PREFIX: &str = "client:attestation:";
const MAX_VERIFIER_RESPONSE_BYTES: u64 = 64 * 1024;

/// 已验证 Proof 上下文中的应用证明校验参数。
pub(super) struct AttestationRequest<'a> {
    /// `X-Tjg-Attestation` 原始凭证（已纳入 Proof 签名绑定）。
    pub attestation: Option<&'a str>,
    /// 已验签的安装 ID。
    pub install_id: &'a str,
    /// 已验签的公钥指纹。
    pub key_id: &'a str,
    /// 本次请求的 Proof nonce（用于验证服务绑定请求上下文）。
    pub nonce: &'a str,
    /// 本次请求的 Proof 时间戳（毫秒）。
    pub timestamp_ms: i64,
    /// 服务端当前时间（毫秒），用于校验凭证过期字段。
    pub now_ms: i64,
    /// HTTP 方法（大写）。
    pub method: &'a str,
    /// 请求路径（含查询串）。
    pub path_with_query: &'a str,
}

/// 将 `X-Tjg-Attestation` 转发给配置的验证服务：仅 2xx 且响应 `{"valid": true}` 视为通过。
///
/// 调用方必须先完成 Proof 验签与 nonce 防重放，并传入已验签的 `install_id`/`key_id`，
/// 避免无效 Proof 触发外部验证请求或验证结果绑定到未验签的请求头。
pub(super) async fn verify_attestation(
    http: &reqwest::Client,
    cache: &CacheManager,
    config: &ClientAccessConfig,
    request: &AttestationRequest<'_>,
) -> Result<(), ClientAccessError> {
    let Some(url) = config.attestation_verification_url.as_deref().map(str::trim).filter(|value| !value.is_empty())
    else {
        return Err(ClientAccessError::Internal(
            "client_access.require_attestation requires attestation_verification_url".to_string(),
        ));
    };
    let Some(attestation) = request.attestation.map(str::trim).filter(|value| !value.is_empty()) else {
        return Err(ClientProofError::AttestationRequired.into());
    };
    let cache_key = format!(
        "{ATTESTATION_CACHE_PREFIX}{}",
        sha256_hex(&format!("{}\n{}\n{}", request.install_id, request.key_id, attestation))
    );
    if config.attestation_cache_ttl_seconds > 0 && cache.get_raw_shared(&cache_key).await.is_some() {
        if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
            metrics.record_client_access_attestation_cache_hit();
        }
        return Ok(());
    }

    let payload = serde_json::json!({
        "attestation": attestation,
        "install_id": request.install_id,
        "key_id": request.key_id,
        "nonce": request.nonce,
        "timestamp_ms": request.timestamp_ms,
        "method": request.method.to_ascii_uppercase(),
        "path": request.path_with_query,
    });
    let mut verifier_request =
        http.post(url).timeout(Duration::from_secs(config.attestation_timeout_seconds)).json(&payload);
    if let Some(reference) = &config.attestation_verifier_auth_token {
        let token = reference
            .resolve()
            .map_err(|error| ClientAccessError::Internal(format!("attestation verifier token failed: {error}")))?;
        if token.trim().is_empty() {
            return Err(ClientAccessError::Internal("attestation verifier auth token is empty".to_string()));
        }
        verifier_request = verifier_request.bearer_auth(token.trim());
    }
    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
        metrics.record_client_access_attestation_verifier_call();
    }
    let response = verifier_request
        .send()
        .await
        .map_err(|e| ClientAccessError::Internal(format!("attestation verifier request failed: {e}")))?;
    if !response.status().is_success() {
        return Err(ClientProofError::AttestationRequired.into());
    }
    if response.content_length().is_some_and(|length| length > MAX_VERIFIER_RESPONSE_BYTES) {
        return Err(ClientAccessError::Internal("attestation verifier response exceeds size limit".to_string()));
    }
    // 流式读取并累计上限：chunked 响应没有 Content-Length，不能依赖头部检查。
    let mut body_bytes = Vec::new();
    let mut body_stream = response.bytes_stream();
    while let Some(chunk) = body_stream.next().await {
        let chunk = chunk.map_err(|error| {
            tracing::warn!(error = %error, "Failed to read attestation verifier response body");
            ClientAccessError::Internal("attestation verifier response read failed".to_string())
        })?;
        if body_bytes.len().saturating_add(chunk.len()) as u64 > MAX_VERIFIER_RESPONSE_BYTES {
            return Err(ClientAccessError::Internal("attestation verifier response exceeds size limit".to_string()));
        }
        body_bytes.extend_from_slice(&chunk);
    }
    let body: serde_json::Value = serde_json::from_slice(&body_bytes)
        .map_err(|_| ClientAccessError::Internal("attestation verifier returned invalid JSON".to_string()))?;
    if body.get("valid").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err(ClientProofError::AttestationRequired.into());
    }
    if let Some(expires_at_ms) = body.get("expires_at_ms").and_then(serde_json::Value::as_i64) {
        if expires_at_ms <= request.now_ms {
            return Err(ClientProofError::AttestationRequired.into());
        }
    }
    if config.attestation_cache_ttl_seconds > 0 {
        let ttl_seconds = match body.get("expires_in_seconds").and_then(serde_json::Value::as_u64) {
            Some(expires_in) => config.attestation_cache_ttl_seconds.min(expires_in),
            None => config.attestation_cache_ttl_seconds,
        };
        if ttl_seconds > 0 {
            cache.set_raw(&cache_key, "1", ttl_seconds).await;
        }
    }
    Ok(())
}
