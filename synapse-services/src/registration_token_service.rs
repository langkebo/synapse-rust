use async_trait::async_trait;
use std::sync::Arc;
use synapse_common::ApiError;
pub use synapse_storage::registration_token::decode_registration_token_cursor;
pub use synapse_storage::registration_token::TokenAuditInput;
use synapse_storage::registration_token::*;
use tracing::{info, instrument};

mod scope;
pub(crate) use scope::{registration_scope_rejection, ScopeRejection};

/// The `RegistrationTokenApi` trait.
#[async_trait]
pub trait RegistrationTokenApi: Send + Sync {
    /// See [`create_token`].
    async fn create_token(&self, request: CreateRegistrationTokenRequest) -> Result<RegistrationToken, ApiError>;
    /// See [`get_token`].
    async fn get_token(&self, token: &str) -> Result<Option<RegistrationToken>, ApiError>;
    /// See [`delete_token`].
    async fn delete_token(&self, id: i64) -> Result<(), ApiError>;
    /// See [`update_token`].
    async fn update_token(
        &self,
        id: i64,
        request: UpdateRegistrationTokenRequest,
    ) -> Result<RegistrationToken, ApiError>;
}

/// The `RegistrationTokenService` struct.
pub struct RegistrationTokenService {
    storage: Arc<synapse_storage::registration_token::RegistrationTokenStorage>,
}

impl RegistrationTokenService {
    /// See [`new`].
    pub fn new(storage: Arc<synapse_storage::registration_token::RegistrationTokenStorage>) -> Self {
        Self { storage }
    }

    /// See [`create_token`].
    #[instrument(skip(self))]
    pub async fn create_token(&self, request: CreateRegistrationTokenRequest) -> Result<RegistrationToken, ApiError> {
        info!("Creating registration token");

        if let Some(ref token) = request.token {
            if self
                .storage
                .get_token(token)
                .await
                .map_err(|e| ApiError::internal_with_cause("Failed to check token", e))?
                .is_some()
            {
                return Err(ApiError::bad_request("Token already exists"));
            }
        }

        let token = self
            .storage
            .create_token(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create token", e))?;

        let token_preview: String = token.token.chars().take(4).collect();
        info!(token_preview = %format!("{token_preview}***"), "Created registration token");

        Ok(token)
    }

    /// See [`get_token`].
    #[instrument(skip(self))]
    pub async fn get_token(&self, token: &str) -> Result<Option<RegistrationToken>, ApiError> {
        let token =
            self.storage.get_token(token).await.map_err(|e| ApiError::internal_with_cause("Failed to get token", e))?;

        Ok(token)
    }

    /// See [`get_token_by_id`].
    #[instrument(skip(self))]
    pub async fn get_token_by_id(&self, id: i64) -> Result<Option<RegistrationToken>, ApiError> {
        let token = self
            .storage
            .get_token_by_id(id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get token", e))?;

        Ok(token)
    }

    /// See [`validate_token`].
    #[instrument(skip(self))]
    pub async fn validate_token(&self, token: &str) -> Result<TokenValidationResult, ApiError> {
        let result = self
            .storage
            .validate_token(token)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to validate token", e))?;

        Ok(result)
    }

    /// Atomically reserve one use of a registration token before account creation.
    ///
    /// Returns `Ok(None)` when the token is unknown, disabled, expired or exhausted.
    pub async fn reserve_token(&self, token: &str) -> Result<Option<i64>, ApiError> {
        self.storage.reserve_token(token).await.map_err(|e| ApiError::internal_with_cause("Failed to reserve token", e))
    }

    /// Release an atomic reservation if account creation failed.
    pub async fn release_token_reservation(&self, token_id: i64) -> Result<(), ApiError> {
        self.storage
            .release_token_reservation(token_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to release token reservation", e))
    }

    /// Record the usage audit row after the account has been created.
    pub async fn record_token_usage(&self, usage: TokenAuditInput<'_>) -> Result<(), ApiError> {
        self.storage
            .record_token_usage(usage)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to record token usage", e))
    }

    /// See [`use_token`].
    #[instrument(skip(self))]
    pub async fn use_token(
        &self,
        token: &str,
        user_id: &str,
        username: Option<&str>,
        email: Option<&str>,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<bool, ApiError> {
        info!(user_id = %user_id, "Using registration token");

        let Some(token_id) = self.reserve_token(token).await? else {
            return Err(ApiError::bad_request("Failed to use token"));
        };
        let usage = TokenAuditInput { token_id, token, user_id, username, email, ip_address, user_agent };
        if let Err(error) = self.record_token_usage(usage).await {
            drop(self.release_token_reservation(token_id).await);
            return Err(error);
        }

        info!(user_id = %user_id, "Used registration token");

        Ok(true)
    }

    /// See [`update_token`].
    #[instrument(skip(self))]
    pub async fn update_token(
        &self,
        id: i64,
        request: UpdateRegistrationTokenRequest,
    ) -> Result<RegistrationToken, ApiError> {
        let _existing = self
            .storage
            .get_token_by_id(id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check token", e))?
            .ok_or_else(|| ApiError::not_found("Token not found"))?;

        let token = self
            .storage
            .update_token(id, request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update token", e))?;

        Ok(token)
    }

    /// See [`delete_token`].
    #[instrument(skip(self))]
    pub async fn delete_token(&self, id: i64) -> Result<(), ApiError> {
        let _existing = self
            .storage
            .get_token_by_id(id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to check token", e))?
            .ok_or_else(|| ApiError::not_found("Token not found"))?;

        self.storage.delete_token(id).await.map_err(|e| ApiError::internal_with_cause("Failed to delete token", e))?;

        info!(token_id = id, "Deleted registration token");

        Ok(())
    }

    /// See [`deactivate_token`].
    #[instrument(skip(self))]
    pub async fn deactivate_token(&self, id: i64) -> Result<(), ApiError> {
        self.storage
            .deactivate_token(id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to deactivate token", e))?;

        info!(token_id = id, "Deactivated registration token");

        Ok(())
    }

    /// See [`get_all_tokens`].
    #[instrument(skip(self))]
    pub async fn get_all_tokens(
        &self,
        limit: i64,
        from: Option<RegistrationTokenCursor>,
    ) -> Result<(Vec<RegistrationToken>, Option<String>), ApiError> {
        let tokens = self
            .storage
            .get_all_tokens(limit, from)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get tokens", e))?;

        Ok(tokens)
    }

    /// See [`get_active_tokens`].
    #[instrument(skip(self))]
    pub async fn get_active_tokens(&self) -> Result<Vec<RegistrationToken>, ApiError> {
        let tokens = self
            .storage
            .get_active_tokens()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get active tokens", e))?;

        Ok(tokens)
    }

    /// See [`get_token_usage`].
    #[instrument(skip(self))]
    pub async fn get_token_usage(&self, token_id: i64) -> Result<Vec<RegistrationTokenUsage>, ApiError> {
        let usage = self
            .storage
            .get_token_usage(token_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get token usage", e))?;

        Ok(usage)
    }

    /// See [`cleanup_expired_tokens`].
    #[instrument(skip(self))]
    pub async fn cleanup_expired_tokens(&self) -> Result<i64, ApiError> {
        info!("Cleaning up expired registration tokens");

        let count = self
            .storage
            .cleanup_expired_tokens()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to cleanup tokens", e))?;

        info!(expired_token_count = count, "Cleaned up expired registration tokens");

        Ok(count)
    }

    /// See [`create_room_invite`].
    #[instrument(skip(self))]
    pub async fn create_room_invite(&self, request: CreateRoomInviteRequest) -> Result<RoomInvite, ApiError> {
        info!(room_id = %request.room_id, "Creating room invite");

        let invite = self
            .storage
            .create_room_invite(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create room invite", e))?;

        Ok(invite)
    }

    /// See [`get_room_invite`].
    #[instrument(skip(self))]
    pub async fn get_room_invite(&self, invite_code: &str) -> Result<Option<RoomInvite>, ApiError> {
        let invite = self
            .storage
            .get_room_invite(invite_code)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get room invite", e))?;

        Ok(invite)
    }

    /// See [`use_room_invite`].
    #[instrument(skip(self))]
    pub async fn use_room_invite(&self, invite_code: &str, invitee_user_id: &str) -> Result<bool, ApiError> {
        info!(invitee_user_id = %invitee_user_id, "Using room invite");

        let success = self
            .storage
            .use_room_invite(invite_code, invitee_user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to use room invite", e))?;

        if !success {
            return Err(ApiError::bad_request("Invalid or expired room invite"));
        }

        Ok(true)
    }

    /// See [`revoke_room_invite`].
    #[instrument(skip(self))]
    pub async fn revoke_room_invite(&self, invite_code: &str, reason: &str) -> Result<(), ApiError> {
        self.storage
            .revoke_room_invite(invite_code, reason)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to revoke room invite", e))?;

        info!(
            invite_code_prefix = %invite_code.chars().take(6).collect::<String>(),
            reason = %reason,
            "Revoked room invite"
        );

        Ok(())
    }

    /// See [`create_batch`].
    #[instrument(skip(self))]
    pub async fn create_batch(
        &self,
        count: i32,
        description: Option<String>,
        expires_at: Option<i64>,
        created_by: Option<String>,
        allowed_email_domains: Option<Vec<String>>,
        auto_join_rooms: Option<Vec<String>>,
    ) -> Result<(String, Vec<String>), ApiError> {
        info!(token_count = count, "Creating registration token batch");

        let batch_id = uuid::Uuid::new_v4().to_string();
        let mut tokens = Vec::new();

        for _ in 0..count {
            let token = RegistrationTokenStorage::generate_token();
            tokens.push(token);
        }

        let batch = RegistrationTokenBatch {
            id: 0,
            batch_id: batch_id.clone(),
            description: description.clone(),
            token_count: count,
            tokens_used: 0,
            created_by: created_by.clone(),
            created_ts: 0,
            expires_at,
            is_enabled: true,
            allowed_email_domains: allowed_email_domains.clone(),
            auto_join_rooms: auto_join_rooms.clone(),
        };

        self.storage
            .create_batch(&batch, &tokens)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create batch", e))?;

        info!(batch_id = %batch_id, token_count = count, "Created registration token batch");

        Ok((batch_id, tokens))
    }

    /// See [`get_batch`].
    #[instrument(skip(self))]
    pub async fn get_batch(&self, batch_id: &str) -> Result<Option<RegistrationTokenBatch>, ApiError> {
        let batch = self
            .storage
            .get_batch(batch_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get batch", e))?;

        Ok(batch)
    }

    /// 校验注册令牌上的注册范围限制（`allowed_user_ids` / `allowed_email_domains`）。
    ///
    /// 这两列此前只在管理端存取与回显，注册流程从不校验 —— 配了等于没配。语义：
    ///
    /// * 两列都为空 ⇒ 放行（令牌只承担「能不能注册」的门禁）；
    /// * `allowed_user_ids` 非空 ⇒ 用户名（localpart 或完整 `@user:server`）必须命中其一；
    ///   此时 `username_provided == false`（服务端自动生成随机 localpart）必然不命中，
    ///   单独给出可诊断的错误；
    /// * `allowed_email_domains` 非空 ⇒ 注册请求**必须**带 `email`，且域名精确命中其一。
    ///   缺邮箱直接拒绝 —— 否则客户端只要不填 `email` 就能绕开域名限制。
    ///
    /// 注意这只是**策略门禁**，不是身份校验：本流程不验证 `email` 的真实归属。
    #[instrument(skip(self))]
    pub async fn check_registration_allowed(
        &self,
        token: &str,
        username: &str,
        username_provided: bool,
        email: Option<&str>,
    ) -> Result<(), ApiError> {
        let token_record = self
            .storage
            .get_token(token)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get token", e))?
            .ok_or_else(|| ApiError::not_found("Token not found"))?;

        let rejection = registration_scope_rejection(
            token_record.allowed_user_ids.as_deref(),
            token_record.allowed_email_domains.as_deref(),
            username,
            email,
        );
        // 不回显允许清单：那是管理端配置，泄漏出去等于给未授权注册者一份可枚举的用户名/域名表。
        match rejection {
            None => Ok(()),
            Some(ScopeRejection::Username) if !username_provided => {
                Err(ApiError::forbidden("This registration token requires an explicit username".to_string()))
            }
            Some(ScopeRejection::Username) => Err(ApiError::forbidden(
                "Registration is not allowed for this username with the provided token".to_string(),
            )),
            // 缺字段是请求问题（400），与「命中了但被拒」（403）区分开。
            Some(ScopeRejection::EmailMissing) => {
                Err(ApiError::bad_request("This registration token requires an email address".to_string()))
            }
            Some(ScopeRejection::EmailDomain) => Err(ApiError::forbidden(
                "Registration is not allowed for this email domain with the provided token".to_string(),
            )),
        }
    }
}

#[async_trait]
impl RegistrationTokenApi for RegistrationTokenService {
    async fn create_token(&self, request: CreateRegistrationTokenRequest) -> Result<RegistrationToken, ApiError> {
        self.create_token(request).await
    }

    async fn get_token(&self, token: &str) -> Result<Option<RegistrationToken>, ApiError> {
        self.get_token(token).await
    }

    async fn delete_token(&self, id: i64) -> Result<(), ApiError> {
        self.delete_token(id).await
    }

    async fn update_token(
        &self,
        id: i64,
        request: UpdateRegistrationTokenRequest,
    ) -> Result<RegistrationToken, ApiError> {
        self.update_token(id, request).await
    }
}

#[cfg(test)]
mod tests;
