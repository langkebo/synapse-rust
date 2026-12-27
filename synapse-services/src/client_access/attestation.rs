//! 可选应用证明（Play Integrity / App Attest / DeviceCheck）验证调用。

use std::time::Duration;

use synapse_common::config::ClientAccessConfig;

use super::{ClientAccessError, ClientProofError, ClientProofHeaders};

/// 将 `X-Tjg-Attestation` 转发给配置的验证服务：仅 2xx 且响应 `{"valid": true}` 视为通过。
pub(super) async fn verify_attestation(
    http: &reqwest::Client,
    config: &ClientAccessConfig,
    headers: &ClientProofHeaders,
) -> Result<(), ClientAccessError> {
    let Some(url) = config.attestation_verification_url.as_deref().map(str::trim).filter(|value| !value.is_empty())
    else {
        return Err(ClientAccessError::Internal(
            "client_access.require_attestation requires attestation_verification_url".to_string(),
        ));
    };
    let Some(attestation) = headers.attestation.as_deref().map(str::trim).filter(|value| !value.is_empty()) else {
        return Err(ClientProofError::AttestationRequired.into());
    };
    let payload = serde_json::json!({
        "attestation": attestation,
        "install_id": headers.install_id.as_deref().map(str::trim).unwrap_or_default(),
        "key_id": headers.key_id.as_deref().map(str::trim).unwrap_or_default(),
    });
    let response = http
        .post(url)
        .timeout(Duration::from_secs(config.attestation_timeout_seconds))
        .json(&payload)
        .send()
        .await
        .map_err(|e| ClientAccessError::Internal(format!("attestation verifier request failed: {e}")))?;
    if !response.status().is_success() {
        return Err(ClientProofError::AttestationRequired.into());
    }
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|_| ClientAccessError::Internal("attestation verifier returned invalid JSON".to_string()))?;
    if body.get("valid").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err(ClientProofError::AttestationRequired.into());
    }
    Ok(())
}
