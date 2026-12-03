//! 内置模块实现：账号有效期、简单 spam 检查器与简单第三方规则。
//!
//! 从 `module_service.rs` 拆出（RD-10）。

use super::*;

/// The `AccountValidityService` struct.
pub struct AccountValidityService {
    storage: Arc<synapse_storage::module::ModuleStorage>,
}

impl AccountValidityService {
    /// See [`new`].
    pub fn new(storage: Arc<synapse_storage::module::ModuleStorage>) -> Self {
        Self { storage }
    }

    /// See [`create_validity`].
    #[instrument(skip(self))]
    pub async fn create_validity(&self, request: CreateAccountValidityRequest) -> Result<AccountValidity, ApiError> {
        let validity = self
            .storage
            .create_account_validity(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create account validity", e))?;

        Ok(validity)
    }

    /// See [`get_validity`].
    #[instrument(skip(self))]
    pub async fn get_validity(&self, user_id: &str) -> Result<Option<AccountValidity>, ApiError> {
        let validity = self
            .storage
            .get_account_validity(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get account validity", e))?;

        Ok(validity)
    }

    /// See [`is_account_valid`].
    #[instrument(skip(self))]
    pub async fn is_account_valid(&self, user_id: &str) -> Result<bool, ApiError> {
        let validity = self.get_validity(user_id).await?;

        if let Some(v) = validity {
            let now = current_timestamp_millis();
            Ok(v.is_valid && v.expiration_at.is_none_or(|e| e > now))
        } else {
            Ok(true)
        }
    }

    /// See [`renew_account`].
    #[instrument(skip(self))]
    pub async fn renew_account(
        &self,
        user_id: &str,
        token: &str,
        new_expiration_ts: i64,
    ) -> Result<AccountValidity, ApiError> {
        let validity = self
            .storage
            .renew_account(user_id, token, new_expiration_ts)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to renew account", e))?;

        Ok(validity)
    }

    /// See [`set_renewal_token`].
    #[instrument(skip(self))]
    pub async fn set_renewal_token(&self, user_id: &str, token: &str) -> Result<(), ApiError> {
        self.storage
            .set_renewal_token(user_id, token)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to set renewal token", e))?;

        Ok(())
    }

    /// See [`get_expired_accounts`].
    #[instrument(skip(self))]
    pub async fn get_expired_accounts(&self, before_ts: i64) -> Result<Vec<AccountValidity>, ApiError> {
        let accounts = self
            .storage
            .get_expired_accounts(before_ts)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get expired accounts", e))?;

        Ok(accounts)
    }
}

/// The `SimpleSpamChecker` struct.
pub struct SimpleSpamChecker {
    name: String,
    blocked_words: Vec<String>,
    max_message_length: usize,
}

impl SimpleSpamChecker {
    /// See [`new`].
    pub fn new(name: &str, blocked_words: Vec<String>, max_message_length: usize) -> Self {
        Self { name: name.to_string(), blocked_words, max_message_length }
    }
}

#[async_trait]
impl SpamChecker for SimpleSpamChecker {
    fn name(&self) -> &str {
        &self.name
    }

    async fn check(&self, context: &SpamCheckContext) -> Result<SpamCheckOutput, ApiError> {
        let content_str = context.content.to_string();

        if content_str.len() > self.max_message_length {
            return Ok(SpamCheckOutput {
                result: SpamCheckResultType::Block,
                score: 100,
                reason: Some(format!("Message exceeds maximum length of {} characters", self.max_message_length)),
                action_taken: Some("blocked".to_string()),
            });
        }

        for word in &self.blocked_words {
            if content_str.to_lowercase().contains(&word.to_lowercase()) {
                return Ok(SpamCheckOutput {
                    result: SpamCheckResultType::Block,
                    score: 80,
                    reason: Some(format!("Message contains blocked word: {word}")),
                    action_taken: Some("blocked".to_string()),
                });
            }
        }

        Ok(SpamCheckOutput { result: SpamCheckResultType::Allow, score: 0, reason: None, action_taken: None })
    }
}

/// The `SimpleThirdPartyRule` struct.
pub struct SimpleThirdPartyRule {
    name: String,
    blocked_event_types: Vec<String>,
    modification: Option<ThirdPartyRuleModification>,
}

impl SimpleThirdPartyRule {
    /// See [`new`].
    pub fn new(name: &str, blocked_event_types: Vec<String>) -> Self {
        Self { name: name.to_string(), blocked_event_types, modification: None }
    }

    /// Attach a content rewrite: events whose type is listed in
    /// `modification.event_types` have their content replaced wholesale by
    /// `modification.content`, mirroring an upstream `check_event_allowed`
    /// that returns `(True, dict)`. `None` leaves the rule reject-only.
    pub fn with_modification(mut self, modification: Option<ThirdPartyRuleModification>) -> Self {
        self.modification = modification;
        self
    }
}

#[async_trait]
impl ThirdPartyRule for SimpleThirdPartyRule {
    fn name(&self) -> &str {
        &self.name
    }

    async fn check(&self, context: &ThirdPartyRuleContext) -> Result<ThirdPartyRuleOutput, ApiError> {
        for blocked_type in &self.blocked_event_types {
            if context.event_type == *blocked_type {
                return Ok(ThirdPartyRuleOutput {
                    is_allowed: false,
                    reason: Some(format!("Event type {blocked_type} is blocked")),
                    modified_content: None,
                });
            }
        }

        if let Some(modification) = &self.modification {
            if modification.event_types.contains(&context.event_type) {
                return Ok(ThirdPartyRuleOutput {
                    is_allowed: true,
                    reason: None,
                    modified_content: Some(modification.content.clone()),
                });
            }
        }

        Ok(ThirdPartyRuleOutput { is_allowed: true, reason: None, modified_content: None })
    }
}
