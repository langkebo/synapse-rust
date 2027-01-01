//! Email-verification token policy (threepid `m.email.identity` flows).
//!
//! Owns token creation/consumption, the single-use claim used by the
//! account-compat flow, and the admin cleanup sweep, so the HTTP layer never
//! touches `EmailVerificationStorage` directly (B4-5c).

use std::sync::Arc;
use synapse_common::error::ApiError;
use synapse_storage::email_verification::EmailVerificationStorage;

pub use synapse_storage::email_verification::EmailVerificationToken;

/// Service over the `email_verification_tokens` table.
pub struct EmailVerificationService {
    storage: Arc<EmailVerificationStorage>,
}

impl EmailVerificationService {
    /// See [`new`].
    pub fn new(storage: Arc<EmailVerificationStorage>) -> Self {
        Self { storage }
    }

    /// Create a verification token, returning its row id (the client-facing
    /// `sid`).
    pub async fn create_verification_token(
        &self,
        email: &str,
        token: &str,
        expires_in_seconds: i64,
        user_id: Option<&str>,
        session_data: Option<serde_json::Value>,
    ) -> Result<i64, ApiError> {
        self.storage
            .create_verification_token(email, token, expires_in_seconds, user_id, session_data)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create email verification token", e))
    }

    /// Validate and consume a submitted token (single-use).
    ///
    /// `inhibit_unknown_session` comes from
    /// `request_token_inhibit_3pid_errors` and makes an unknown `sid` fail with
    /// the same error as a wrong token (see the storage-layer docs).
    pub async fn validate_and_consume_token(
        &self,
        token_id: i64,
        submitted_token: &str,
        client_secret: &str,
        inhibit_unknown_session: bool,
    ) -> Result<EmailVerificationToken, ApiError> {
        self.storage.validate_and_consume_token(token_id, submitted_token, client_secret, inhibit_unknown_session).await
    }

    /// Atomically claim an already-used token row, for the "the token was
    /// already consumed, return the previous result" flow.
    pub async fn claim_used_token(&self, token_id: i64) -> Result<Option<EmailVerificationToken>, ApiError> {
        self.storage
            .claim_used_token(token_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to claim used email verification token", e))
    }

    /// 仅在 `client_secret` 与已验证会话匹配时才物理删除 token 行。
    ///
    /// 否则任意知道/猜中 `sid` 的调用方都能用错误 secret 触发 claim，把受害者
    /// 尚未兑换的会话提前删除（拒绝服务）。校验失败时不触碰落库状态。
    pub async fn claim_used_token_with_secret(
        &self,
        token_id: i64,
        client_secret: &str,
    ) -> Result<Option<EmailVerificationToken>, ApiError> {
        let Some(token) = self.get_verification_token_by_id(token_id).await? else {
            return Ok(None);
        };
        if !token.is_used {
            return Ok(None);
        }
        if !session_secret_matches(token.session_data.as_ref(), client_secret) {
            return Err(ApiError::bad_request("Client secret mismatch".to_string()));
        }
        // 先校验 secret 再 claim：错误 secret 不会删除会话行。
        self.claim_used_token(token_id).await
    }

    /// Fetch a token row by id (used to assert on token state in flows and
    /// tests; returns `None` once the row has been consumed).
    pub async fn get_verification_token_by_id(
        &self,
        token_id: i64,
    ) -> Result<Option<EmailVerificationToken>, ApiError> {
        self.storage
            .get_verification_token_by_id(token_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get verification token", e))
    }

    /// Delete expired tokens, returning how many rows were removed.
    pub async fn cleanup_expired_tokens(&self) -> Result<i64, ApiError> {
        self.storage
            .cleanup_expired_tokens()
            .await
            .map_err(|e| ApiError::internal_with_cause("Email token cleanup failed", e))
    }
}

/// 提取并比对会话数据中的 client_secret（字符串或对象两种历史格式）。
pub(crate) fn session_secret_matches(session_data: Option<&serde_json::Value>, client_secret: &str) -> bool {
    let stored = match session_data {
        Some(serde_json::Value::String(secret)) => Some(secret.as_str()),
        Some(serde_json::Value::Object(map)) => map.get("client_secret").and_then(|v| v.as_str()),
        _ => None,
    };
    stored == Some(client_secret)
}

#[cfg(test)]
mod tests {
    use super::session_secret_matches;
    use serde_json::json;

    #[test]
    fn session_secret_matches_supported_formats() {
        assert!(session_secret_matches(Some(&json!("s3cret")), "s3cret"));
        assert!(session_secret_matches(Some(&json!({"client_secret": "s3cret"})), "s3cret"));
        assert!(!session_secret_matches(Some(&json!("other")), "s3cret"));
        assert!(!session_secret_matches(Some(&json!({})), "s3cret"));
        assert!(!session_secret_matches(None, "s3cret"));
    }
}
