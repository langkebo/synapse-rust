//! Proof 头解析、路由豁免 / 回退判定与统一错误码映射。

use axum::http::HeaderMap;
use synapse_common::error::{ApiError, ApiErrorKind, MatrixErrorCode};
use synapse_services::client_access::{
    ClientAccessError, ClientProofError, ClientProofHeaders, HEADER_ATTESTATION, HEADER_INSTALL_ID, HEADER_KEY_ID,
    HEADER_NONCE, HEADER_PLATFORM, HEADER_PROOF, HEADER_PROOF_VERSION, HEADER_PUBLIC_KEY, HEADER_TIMESTAMP,
    HEADER_TOKEN_HASH,
};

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

pub(super) fn parse_proof_headers(headers: &HeaderMap) -> ClientProofHeaders {
    ClientProofHeaders {
        version: header_value(headers, HEADER_PROOF_VERSION),
        install_id: header_value(headers, HEADER_INSTALL_ID),
        key_id: header_value(headers, HEADER_KEY_ID),
        timestamp: header_value(headers, HEADER_TIMESTAMP),
        nonce: header_value(headers, HEADER_NONCE),
        token_hash: header_value(headers, HEADER_TOKEN_HASH),
        public_key: header_value(headers, HEADER_PUBLIC_KEY),
        proof: header_value(headers, HEADER_PROOF),
        attestation: header_value(headers, HEADER_ATTESTATION),
        platform: header_value(headers, HEADER_PLATFORM),
    }
}

/// 应用服务（Application Service）内部通道路径：使用 `as_token`/HS token 鉴权，
/// 不经过桌面端/移动端客户端 Proof 校验。
fn is_appservice_path(path: &str) -> bool {
    path.starts_with("/_matrix/client/v3/appservice/")
        || path.starts_with("/_matrix/client/v1/appservice/")
        || path.starts_with("/_matrix/client/unstable/io.element.msc4512/appservice/")
        || path.starts_with("/_matrix/app/v1/")
        || (path.starts_with("/_matrix/client/v1/user/") && path.ends_with("/appservice"))
}

/// 内部通道 / 协议探测路径豁免客户端 Proof 校验。
pub(super) fn is_exempt(path: &str) -> bool {
    path == "/health"
        || path == "/_matrix/client/versions"
        || path == "/_matrix/client/v3/versions"
        || path.starts_with("/.well-known/")
        || path.starts_with("/_matrix/federation/")
        || path.starts_with("/_matrix/key/")
        || path.starts_with("/_synapse/worker/")
        || is_appservice_path(path)
}

/// 浏览器回退页：`app_only` 模式下必须拒绝，避免回落到浏览器登录面。
pub(super) fn is_browser_fallback_path(path: &str) -> bool {
    path == "/_matrix/static/client/login/"
        || path == "/_matrix/static/client/login"
        || path.starts_with("/_matrix/static/client/login/")
        || (path.starts_with("/_matrix/client/") && path.ends_with("/fallback/web"))
}

pub(super) fn matrix_code_for(error: &ClientProofError) -> MatrixErrorCode {
    match error {
        ClientProofError::ProofRequired(_) => MatrixErrorCode::ClientProofRequired,
        ClientProofError::Replay => MatrixErrorCode::ClientProofReplay,
        ClientProofError::Forbidden(_) => MatrixErrorCode::ClientForbidden,
        ClientProofError::Revoked => MatrixErrorCode::ClientRevoked,
        ClientProofError::AttestationRequired => MatrixErrorCode::ClientAttestationRequired,
        ClientProofError::AttestationUnavailable => MatrixErrorCode::ClientAttestationUnavailable,
        ClientProofError::BindingMismatch => MatrixErrorCode::ClientBindingMismatch,
    }
}

/// 将服务层错误转换为统一的 Matrix `ApiError`。
pub(crate) fn client_access_api_error(error: ClientAccessError) -> ApiError {
    match error {
        ClientAccessError::Proof(proof_error) => {
            let kind = match proof_error.status_code() {
                401 => ApiErrorKind::Unauthorized,
                503 => ApiErrorKind::ServiceUnavailable,
                _ => ApiErrorKind::Forbidden,
            };
            ApiError { kind, code: matrix_code_for(&proof_error), message: proof_error.message(), cause: None }
        }
        ClientAccessError::Internal(message) => ApiError::internal(message),
    }
}

pub(super) fn error_code(error: &ClientAccessError) -> &'static str {
    match error {
        ClientAccessError::Proof(proof) => proof.code(),
        ClientAccessError::Internal(_) => "M_UNKNOWN",
    }
}

pub(super) fn error_text(error: &ClientAccessError) -> String {
    match error {
        ClientAccessError::Proof(proof) => proof.message(),
        ClientAccessError::Internal(message) => message.clone(),
    }
}
