use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::sync::Arc;
use synapse_common::error::ApiError;

/// The `UserThreepid` struct.
#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct UserThreepid {
    /// The `id` field.
    pub id: i64,
    /// The `user_id` field.
    pub user_id: String,
    /// The `medium` field.
    pub medium: String,
    /// The `address` field.
    pub address: String,
    /// The `validated_at` field.
    pub validated_at: Option<i64>,
    /// The `added_ts` field.
    pub added_ts: i64,
    /// The `is_verified` field.
    pub is_verified: bool,
    /// The `verification_token` field.
    pub verification_token: Option<String>,
    /// The `verification_expires_at` field.
    pub verification_expires_at: Option<i64>,
}

/// The `CreateThreepidRequest` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateThreepidRequest {
    /// The `user_id` field.
    pub user_id: String,
    /// The `medium` field.
    pub medium: String,
    /// The `address` field.
    pub address: String,
    /// The `verification_token` field.
    pub verification_token: Option<String>,
    #[serde(rename = "verification_expires_ts")]
    /// The `verification_expires_at` field.
    pub verification_expires_at: Option<i64>,
}

/// The `ThreepidValidationSession` struct.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ThreepidValidationSession {
    /// The `id` field.
    pub id: i64,
    /// The `session_id` field.
    pub session_id: String,
    /// The `medium` field.
    pub medium: String,
    /// The `address` field.
    pub address: String,
    /// The `client_secret` field.
    pub client_secret: String,
    /// The `token` field.
    pub token: String,
    /// The `send_attempt` field.
    pub send_attempt: i32,
    /// The `next_link` field.
    pub next_link: Option<String>,
    /// The `is_validated` field.
    pub is_validated: bool,
    /// The `validated_at` field.
    pub validated_at: Option<i64>,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `expires_at` field.
    pub expires_at: i64,
}

/// The `ThreepidStorage` struct.
#[derive(Clone)]
pub struct ThreepidStorage {
    pool: Arc<PgPool>,
}

/// The `ThreepidStoreApi` trait.
#[async_trait]
pub trait ThreepidStoreApi: Send + Sync {
    /// See [`get_verified_threepid_by_address`].
    async fn get_verified_threepid_by_address(
        &self,
        medium: &str,
        address: &str,
    ) -> Result<Option<UserThreepid>, ApiError>;

    /// See [`get_threepids_by_user`].
    async fn get_threepids_by_user(&self, user_id: &str) -> Result<Vec<UserThreepid>, ApiError>;

    /// See [`add_verified_threepid`].
    async fn add_verified_threepid(
        &self,
        user_id: &str,
        medium: &str,
        address: &str,
        validated_at: i64,
        added_ts: i64,
    ) -> Result<u64, ApiError>;

    /// See [`remove_threepid`].
    async fn remove_threepid(&self, user_id: &str, medium: &str, address: &str) -> Result<bool, ApiError>;

    /// See [`add_threepid`].
    async fn add_threepid(&self, request: CreateThreepidRequest) -> Result<UserThreepid, ApiError>;

    /// See [`verify_threepid`].
    async fn verify_threepid(&self, user_id: &str, medium: &str, address: &str) -> Result<bool, ApiError>;

    // Validation session methods (used by route handlers)
    #[allow(clippy::too_many_arguments)]
    /// See [`create_validation_session`].
    async fn create_validation_session(
        &self,
        session_id: &str,
        medium: &str,
        address: &str,
        client_secret: &str,
        token: &str,
        next_link: Option<&str>,
        created_ts: i64,
        expires_at: i64,
    ) -> Result<i64, ApiError>;

    /// See [`get_validation_session`].
    async fn get_validation_session(
        &self,
        session_id: &str,
        client_secret: &str,
        token: &str,
    ) -> Result<Option<ThreepidValidationSession>, ApiError>;

    /// See [`mark_validation_validated`].
    async fn mark_validation_validated(&self, id: i64) -> Result<(), ApiError>;
}

mod api;
mod crud;
mod validation_session;

#[cfg(test)]
mod db_tests;
#[cfg(test)]
mod tests;
