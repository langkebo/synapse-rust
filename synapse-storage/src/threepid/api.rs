//! `ThreepidStoreApi` trait 的 `ThreepidStorage` 实现（委托到固有方法）。

use async_trait::async_trait;
use synapse_common::error::ApiError;

use super::{CreateThreepidRequest, ThreepidStorage, ThreepidStoreApi, ThreepidValidationSession, UserThreepid};

#[async_trait]
impl ThreepidStoreApi for ThreepidStorage {
    async fn get_verified_threepid_by_address(
        &self,
        medium: &str,
        address: &str,
    ) -> Result<Option<UserThreepid>, ApiError> {
        self.get_verified_threepid_by_address(medium, address).await
    }

    async fn get_threepids_by_user(&self, user_id: &str) -> Result<Vec<UserThreepid>, ApiError> {
        self.get_threepids_by_user(user_id).await
    }

    async fn add_verified_threepid(
        &self,
        user_id: &str,
        medium: &str,
        address: &str,
        validated_at: i64,
        added_ts: i64,
    ) -> Result<u64, ApiError> {
        self.add_verified_threepid(user_id, medium, address, validated_at, added_ts).await
    }

    async fn remove_threepid(&self, user_id: &str, medium: &str, address: &str) -> Result<bool, ApiError> {
        self.remove_threepid(user_id, medium, address).await
    }

    async fn add_threepid(&self, request: CreateThreepidRequest) -> Result<UserThreepid, ApiError> {
        self.add_threepid(request).await
    }

    async fn verify_threepid(&self, user_id: &str, medium: &str, address: &str) -> Result<bool, ApiError> {
        self.verify_threepid(user_id, medium, address).await
    }

    // reason: `create_validation_session` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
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
    ) -> Result<i64, ApiError> {
        self.create_validation_session(
            session_id,
            medium,
            address,
            client_secret,
            token,
            next_link,
            created_ts,
            expires_at,
        )
        .await
    }

    async fn get_validation_session(
        &self,
        session_id: &str,
        client_secret: &str,
        token: &str,
    ) -> Result<Option<ThreepidValidationSession>, ApiError> {
        self.get_validation_session(session_id, client_secret, token).await
    }

    async fn mark_validation_validated(&self, id: i64) -> Result<(), ApiError> {
        self.mark_validation_validated(id).await
    }
}
