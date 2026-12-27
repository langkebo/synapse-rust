//! 防重放 nonce 头的格式前置校验。
//!
//! 权威的 nonce 重放判定在 `synapse_services::client_access::ClientAccessService::verify_request`
//! 内通过缓存原子 claim 完成；这里在进入服务层（缓存/存储访问）之前做一次同规则的快速失败，
//! 避免格式非法的请求触发无谓的存储查询。

use synapse_services::client_access::ClientProofError;

/// 校验 `X-Tjg-Nonce` 是否满足协议约束：16..=64 位 base64url 字符。
pub(super) fn validate_nonce_header(nonce: Option<&str>) -> Result<(), ClientProofError> {
    let nonce = nonce.ok_or_else(|| ClientProofError::ProofRequired("nonce header is required".into()))?;
    if !(16..=64).contains(&nonce.len()) {
        return Err(ClientProofError::ProofRequired("nonce length must be 16..=64".into()));
    }
    if !nonce.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_') {
        return Err(ClientProofError::ProofRequired("nonce must be base64url characters".into()));
    }
    Ok(())
}
