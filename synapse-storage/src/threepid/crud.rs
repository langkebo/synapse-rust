//! 3PID 记录的单条/列表读写：新增、查询、验证、删除与过期清理。

use sqlx::PgPool;
use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;

use super::{CreateThreepidRequest, ThreepidStorage, UserThreepid};

impl ThreepidStorage {
    /// See [`new`].
    pub fn new(pool: &PgPool) -> Self {
        Self { pool: Arc::new(pool.clone()) }
    }

    /// See [`add_threepid`].
    pub async fn add_threepid(&self, request: CreateThreepidRequest) -> Result<UserThreepid, ApiError> {
        let now = current_timestamp_millis();

        // C18: `is_verified` is nullable in the catalog (`BOOLEAN DEFAULT false`, no
        // NOT NULL) while the struct field is a plain `bool` ⇒ `AS "is_verified!"`.
        let threepid = sqlx::query_as!(
            UserThreepid,
            r#"
            INSERT INTO user_threepids (user_id, medium, address, added_ts, is_verified, verification_token, verification_expires_at)
            VALUES ($1, $2, $3, $4, FALSE, $5, $6)
            RETURNING
                id,
                user_id,
                medium,
                address,
                validated_at,
                added_ts,
                is_verified AS "is_verified!",
                verification_token,
                verification_expires_at
            "#,
            request.user_id.as_str(),
            request.medium.as_str(),
            request.address.as_str(),
            now,
            request.verification_token.as_deref(),
            request.verification_expires_at,
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to add threepid", e))?;

        Ok(threepid)
    }

    /// See [`get_threepid`].
    pub async fn get_threepid(
        &self,
        user_id: &str,
        medium: &str,
        address: &str,
    ) -> Result<Option<UserThreepid>, ApiError> {
        let threepid = sqlx::query_as!(
            UserThreepid,
            r#"
            SELECT
                id,
                user_id,
                medium,
                address,
                validated_at,
                added_ts,
                is_verified AS "is_verified!",
                verification_token,
                verification_expires_at
            FROM user_threepids
            WHERE user_id = $1 AND medium = $2 AND address = $3
            "#,
            user_id,
            medium,
            address,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get threepid", e))?;

        Ok(threepid)
    }

    /// See [`get_threepids_by_user`].
    pub async fn get_threepids_by_user(&self, user_id: &str) -> Result<Vec<UserThreepid>, ApiError> {
        let threepids = sqlx::query_as!(
            UserThreepid,
            r#"
            SELECT
                id,
                user_id,
                medium,
                address,
                validated_at,
                added_ts,
                is_verified AS "is_verified!",
                verification_token,
                verification_expires_at
            FROM user_threepids
            WHERE user_id = $1
            ORDER BY added_ts DESC
            "#,
            user_id,
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get threepids", e))?;

        Ok(threepids)
    }

    /// See [`get_pending_threepids`].
    ///
    /// "Pending" means the 3PID has never been validated: `add_threepid` (the only
    /// production write path, `:157`) inserts `validated_at IS NULL`. The predicate used
    /// to be the bare `validated_at < added_ts`, which is NULL for every row that path
    /// produces, so the method returned nothing for exactly the rows it exists to list
    /// (D-34). Rows that *were* validated after being added are excluded.
    pub async fn get_pending_threepids(&self, limit: i64) -> Result<Vec<UserThreepid>, ApiError> {
        let threepids = sqlx::query_as!(
            UserThreepid,
            r#"
            SELECT
                id,
                user_id,
                medium,
                address,
                validated_at,
                added_ts,
                is_verified AS "is_verified!",
                verification_token,
                verification_expires_at
            FROM user_threepids
            WHERE validated_at IS NULL OR validated_at < added_ts
            ORDER BY added_ts DESC
            LIMIT $1
            "#,
            limit,
        )
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get pending threepids", e))?;

        Ok(threepids)
    }

    /// See [`get_threepid_by_address`].
    pub async fn get_threepid_by_address(&self, medium: &str, address: &str) -> Result<Option<UserThreepid>, ApiError> {
        let threepid = sqlx::query_as!(
            UserThreepid,
            r#"
            SELECT
                id,
                user_id,
                medium,
                address,
                validated_at,
                added_ts,
                is_verified AS "is_verified!",
                verification_token,
                verification_expires_at
            FROM user_threepids
            WHERE medium = $1 AND address = $2
            "#,
            medium,
            address,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get threepid by address", e))?;

        Ok(threepid)
    }

    /// See [`get_verified_threepid_by_address`].
    pub async fn get_verified_threepid_by_address(
        &self,
        medium: &str,
        address: &str,
    ) -> Result<Option<UserThreepid>, ApiError> {
        let threepid = sqlx::query_as!(
            UserThreepid,
            r#"
            SELECT
                id,
                user_id,
                medium,
                address,
                validated_at,
                added_ts,
                is_verified AS "is_verified!",
                verification_token,
                verification_expires_at
            FROM user_threepids
            WHERE medium = $1 AND address = $2 AND is_verified = TRUE
            "#,
            medium,
            address,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get verified threepid by address", e))?;

        Ok(threepid)
    }

    /// See [`verify_threepid`].
    pub async fn verify_threepid(&self, user_id: &str, medium: &str, address: &str) -> Result<bool, ApiError> {
        let now = current_timestamp_millis();

        let result = sqlx::query!(
            r"
            UPDATE user_threepids
            SET is_verified = TRUE, validated_at = $4, verification_token = NULL, verification_expires_at = NULL
            WHERE user_id = $1 AND medium = $2 AND address = $3
            ",
            user_id,
            medium,
            address,
            now,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to verify threepid", e))?;

        Ok(result.rows_affected() > 0)
    }

    /// See [`verify_threepid_by_token`].
    pub async fn verify_threepid_by_token(&self, token: &str) -> Result<Option<UserThreepid>, ApiError> {
        let now = current_timestamp_millis();

        let threepid = sqlx::query_as!(
            UserThreepid,
            r#"
            UPDATE user_threepids
            SET is_verified = TRUE, validated_at = $2, verification_token = NULL, verification_expires_at = NULL
            WHERE verification_token = $1 AND verification_expires_at > $2
            RETURNING
                id,
                user_id,
                medium,
                address,
                validated_at,
                added_ts,
                is_verified AS "is_verified!",
                verification_token,
                verification_expires_at
            "#,
            token,
            now,
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to verify threepid by token", e))?;

        Ok(threepid)
    }

    /// See [`remove_threepid`].
    pub async fn remove_threepid(&self, user_id: &str, medium: &str, address: &str) -> Result<bool, ApiError> {
        let result = sqlx::query!(
            r"
            DELETE FROM user_threepids
            WHERE user_id = $1 AND medium = $2 AND address = $3
            ",
            user_id,
            medium,
            address,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to remove threepid", e))?;

        Ok(result.rows_affected() > 0)
    }

    /// See [`add_verified_threepid`].
    pub async fn add_verified_threepid(
        &self,
        user_id: &str,
        medium: &str,
        address: &str,
        validated_at: i64,
        added_ts: i64,
    ) -> Result<u64, ApiError> {
        let result = sqlx::query!(
            r"
            INSERT INTO user_threepids (user_id, medium, address, validated_at, added_ts, is_verified)
            VALUES ($1, $2, $3, $4, $5, TRUE)
            ON CONFLICT (medium, address) DO UPDATE
            SET validated_at = EXCLUDED.validated_at,
                is_verified = TRUE
            WHERE user_threepids.user_id = EXCLUDED.user_id
            ",
            user_id,
            medium,
            address,
            validated_at,
            added_ts,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to add verified threepid", e))?;

        Ok(result.rows_affected())
    }

    /// See [`remove_threepids_by_user`].
    pub async fn remove_threepids_by_user(&self, user_id: &str) -> Result<u64, ApiError> {
        let result = sqlx::query!(
            r"
            DELETE FROM user_threepids
            WHERE user_id = $1
            ",
            user_id,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to remove threepids", e))?;

        Ok(result.rows_affected())
    }

    /// See [`cleanup_expired_verifications`].
    pub async fn cleanup_expired_verifications(&self) -> Result<u64, ApiError> {
        let now = current_timestamp_millis();

        let result = sqlx::query!(
            r"
            DELETE FROM user_threepids
            WHERE is_verified = FALSE AND verification_expires_at IS NOT NULL AND verification_expires_at < $1
            ",
            now,
        )
        .execute(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to cleanup expired verifications", e))?;

        Ok(result.rows_affected())
    }
}
