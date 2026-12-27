//! 3PID 验证会话（validation session）的创建、查询、置为已验证与清理。

use synapse_common::auth_secrets_runtime::{email_token_hash, email_token_hash_candidates};
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;

use super::{ThreepidStorage, ThreepidValidationSession};

impl ThreepidStorage {
    // === Validation Session Methods (Architecture Gap #2: 3PID Verification) ===

    /// See [`create_validation_session`].
    // reason: `create_validation_session` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    pub async fn create_validation_session(
        &self,
        session_id: &str,
        medium: &str,
        address: &str,
        client_secret: &str,
        token: &str,
        next_link: Option<&str>,
        created_ts: i64,
        expires_at: i64,
    ) -> Result<i64, ApiError> {
        // Store only the HMAC token hash, never the raw token, so a DB leak
        // cannot be replayed against `submitToken` (审查 #30).
        let token_hash = email_token_hash(token);
        sqlx::query_scalar!(
            r"
            INSERT INTO threepid_validation_session
            (session_id, medium, address, client_secret, token, next_link, created_ts, expires_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            RETURNING id
            ",
            session_id,
            medium,
            address,
            client_secret,
            token_hash.as_str(),
            next_link,
            created_ts,
            expires_at,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to create validation session", e))
    }

    /// See [`get_validation_session`].
    pub async fn get_validation_session(
        &self,
        session_id: &str,
        client_secret: &str,
        token: &str,
    ) -> Result<Option<ThreepidValidationSession>, ApiError> {
        let now = current_timestamp_millis();
        let mut matched = None;
        for token_hash in email_token_hash_candidates(token) {
            matched = sqlx::query_as!(
                ThreepidValidationSession,
                r"
            SELECT id, session_id, medium, address, client_secret, token,
                send_attempt, next_link, is_validated, validated_at, created_ts, expires_at
            FROM threepid_validation_session
            WHERE session_id = $1 AND client_secret = $2 AND token = $3
            AND is_validated = FALSE AND expires_at > $4
            ",
                session_id,
                client_secret,
                token_hash.as_str(),
                now,
            )
            .fetch_optional(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get validation session", e))?;
            if matched.is_some() {
                break;
            }
        }
        Ok(matched)
    }

    /// See [`get_validation_session_by_token`].
    pub async fn get_validation_session_by_token(
        &self,
        token: &str,
    ) -> Result<Option<ThreepidValidationSession>, ApiError> {
        let mut matched = None;
        for token_hash in email_token_hash_candidates(token) {
            matched = sqlx::query_as!(
                ThreepidValidationSession,
                r"
            SELECT id, session_id, medium, address, client_secret, token,
                send_attempt, next_link, is_validated, validated_at, created_ts, expires_at
            FROM threepid_validation_session WHERE token = $1
            ",
                token_hash.as_str(),
            )
            .fetch_optional(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get validation session by token", e))?;
            if matched.is_some() {
                break;
            }
        }
        Ok(matched)
    }

    /// See [`mark_validation_validated`].
    pub async fn mark_validation_validated(&self, id: i64) -> Result<(), ApiError> {
        sqlx::query!(
            r"
            UPDATE threepid_validation_session
            SET is_validated = TRUE, validated_at = $2
            WHERE id = $1 AND is_validated = FALSE
            ",
            id,
            current_timestamp_millis(),
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to mark session validated", e))?;

        Ok(())
    }

    /// See [`increment_validation_send_attempt`].
    pub async fn increment_validation_send_attempt(&self, id: i64) -> Result<(), ApiError> {
        sqlx::query!("UPDATE threepid_validation_session SET send_attempt = send_attempt + 1 WHERE id = $1", id,)
            .execute(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to increment send attempt", e))?;

        Ok(())
    }

    /// See [`cleanup_expired_validation_sessions`].
    pub async fn cleanup_expired_validation_sessions(&self) -> Result<u64, ApiError> {
        sqlx::query!("DELETE FROM threepid_validation_session WHERE expires_at < $1", current_timestamp_millis())
            .execute(&*self.pool)
            .await
            .map(|r| r.rows_affected())
            .map_err(|e| ApiError::internal_with_cause("Failed to cleanup sessions", e))
    }
}
