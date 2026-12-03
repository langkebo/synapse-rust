use async_trait::async_trait;
use std::sync::Arc;
use std::time::Instant;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use synapse_common::{ThirdPartyRuleModification, ThirdPartyRulesConfig};
use synapse_storage::module::*;
pub use synapse_storage::module::{
    AccountDataCallback, AccountValidity, CreateAccountDataCallbackRequest, CreateAccountValidityRequest,
    CreateMediaCallbackRequest, CreateModuleRequest, CreatePasswordAuthProviderRequest, MediaCallback, Module,
    PasswordAuthProvider, SpamCheckResult, ThirdPartyRuleResult,
};
use tracing::{error, info, instrument, warn};

mod admission;
mod builtin;
mod password_auth;
mod types;

pub use admission::{consult_event_admission, consult_event_admission_with_state, EventAdmissionGate};
pub use builtin::{AccountValidityService, SimpleSpamChecker, SimpleThirdPartyRule};
pub use types::*;

/// The `ModuleRegistry` struct.
pub struct ModuleRegistry {
    spam_checkers: Vec<Arc<dyn SpamChecker>>,
    third_party_rules: Vec<Arc<dyn ThirdPartyRule>>,
    password_providers: Vec<Arc<dyn PasswordAuthProviderTrait>>,
}

impl ModuleRegistry {
    /// See [`new`].
    pub fn new() -> Self {
        Self { spam_checkers: Vec::new(), third_party_rules: Vec::new(), password_providers: Vec::new() }
    }

    /// See [`register_spam_checker`].
    pub fn register_spam_checker(&mut self, checker: Arc<dyn SpamChecker>) {
        info!(module_name = %checker.name(), module_type = %"spam_checker", "Registering spam checker");
        self.spam_checkers.push(checker);
    }

    /// See [`register_third_party_rule`].
    pub fn register_third_party_rule(&mut self, rule: Arc<dyn ThirdPartyRule>) {
        info!(module_name = %rule.name(), module_type = %"third_party_rule", "Registering third party rule");
        self.third_party_rules.push(rule);
    }

    /// See [`register_password_provider`].
    pub fn register_password_provider(&mut self, provider: Arc<dyn PasswordAuthProviderTrait>) {
        info!(module_name = %provider.name(), module_type = %"password_provider", "Registering password provider");
        self.password_providers.push(provider);
    }

    /// See [`spam_checkers`].
    pub fn spam_checkers(&self) -> &[Arc<dyn SpamChecker>] {
        &self.spam_checkers
    }

    /// See [`third_party_rules`].
    pub fn third_party_rules(&self) -> &[Arc<dyn ThirdPartyRule>] {
        &self.third_party_rules
    }

    /// See [`password_providers`].
    pub fn password_providers(&self) -> &[Arc<dyn PasswordAuthProviderTrait>] {
        &self.password_providers
    }
}

impl Default for ModuleRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// The `ModuleService` struct.
pub struct ModuleService {
    storage: Arc<synapse_storage::module::ModuleStorage>,
    registry: Arc<tokio::sync::RwLock<ModuleRegistry>>,
    /// Per-rule-call timeout (`third_party_rules.rule_timeout_ms`), enforced by
    /// [`consult_event_admission`]. See [`EventAdmissionGate::event_rule_timeout`].
    rule_timeout: std::time::Duration,
    /// Shared `room_state:{room_id}` cache, used to build the state a rule sees.
    ///
    /// The same entry sliding-sync reads — see [`crate::room_state_cache`] for the
    /// single implementation and the invalidation contract.
    state_cache: Arc<synapse_cache::CacheManager>,
}

impl ModuleService {
    /// See [`new`].
    pub fn new(
        storage: Arc<synapse_storage::module::ModuleStorage>,
        state_cache: Arc<synapse_cache::CacheManager>,
        rule_timeout: std::time::Duration,
    ) -> Self {
        Self { storage, registry: Arc::new(tokio::sync::RwLock::new(ModuleRegistry::new())), rule_timeout, state_cache }
    }

    /// See [`register_module`].
    #[instrument(skip(self))]
    pub async fn register_module(&self, request: CreateModuleRequest) -> Result<Module, ApiError> {
        info!(module_name = %request.module_name, module_type = %request.module_type, "Registering module");

        let module = self
            .storage
            .register_module(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to register module", e))?;

        Ok(module)
    }

    /// See [`get_module`].
    #[instrument(skip(self))]
    pub async fn get_module(&self, module_name: &str) -> Result<Option<Module>, ApiError> {
        let module = self
            .storage
            .get_module(module_name)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get module", e))?;

        Ok(module)
    }

    /// See [`get_modules_by_type`].
    #[instrument(skip(self))]
    pub async fn get_modules_by_type(&self, module_type: &str) -> Result<Vec<Module>, ApiError> {
        let modules = self
            .storage
            .get_modules_by_type(module_type)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get modules", e))?;

        Ok(modules)
    }

    /// See [`get_all_modules`].
    #[instrument(skip(self))]
    pub async fn get_all_modules(
        &self,
        limit: i64,
        from: Option<String>,
    ) -> Result<(Vec<Module>, Option<String>), ApiError> {
        let (modules, next_from) = self
            .storage
            .get_all_modules(limit, from)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get modules", e))?;

        Ok((modules, next_from))
    }

    /// See [`update_module_config`].
    #[instrument(skip(self))]
    pub async fn update_module_config(&self, module_name: &str, config: serde_json::Value) -> Result<Module, ApiError> {
        let module = self
            .storage
            .update_module_config(module_name, config)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update module config", e))?;

        Ok(module)
    }

    /// See [`enable_module`].
    #[instrument(skip(self))]
    pub async fn enable_module(&self, module_name: &str, enabled: bool) -> Result<Module, ApiError> {
        let module = self
            .storage
            .enable_module(module_name, enabled)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to enable/disable module", e))?;

        Ok(module)
    }

    /// See [`delete_module`].
    #[instrument(skip(self))]
    pub async fn delete_module(&self, module_name: &str) -> Result<(), ApiError> {
        self.storage
            .delete_module(module_name)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete module", e))?;

        Ok(())
    }

    /// See [`check_spam`].
    #[instrument(skip(self))]
    pub async fn check_spam(&self, context: &SpamCheckContext) -> Result<SpamCheckOutput, ApiError> {
        // 快照 checker 列表后立即释放读锁：checker.check().await 可能耗时较长，
        // 持锁会阻塞模块注册/注销（BE-05）。
        let checkers = self.registry.read().await.spam_checkers().to_vec();

        if checkers.is_empty() {
            return Ok(SpamCheckOutput {
                result: SpamCheckResultType::Allow,
                score: 0,
                reason: None,
                action_taken: None,
            });
        }

        let mut final_result =
            SpamCheckOutput { result: SpamCheckResultType::Allow, score: 0, reason: None, action_taken: None };

        for checker in checkers {
            let start = Instant::now();
            let module_name = checker.name().to_string();

            match checker.check(context).await {
                Ok(output) => {
                    let execution_time = start.elapsed().as_millis() as i64;

                    if let Err(e) = self
                        .storage
                        .create_spam_check_result(CreateSpamCheckRequest {
                            event_id: context.event_id.clone(),
                            room_id: context.room_id.clone(),
                            sender: context.sender.clone(),
                            event_type: context.event_type.clone(),
                            content: context.content.clone(),
                            result: output.result.as_str().to_string(),
                            score: Some(output.score),
                            reason: output.reason.clone(),
                            checker_module: module_name.clone(),
                            action_taken: output.action_taken.clone(),
                        })
                        .await
                    {
                        warn!(error = %e, module_name = %module_name, "垃圾检查结果审计写入失败");
                    }

                    if let Err(e) = self.storage.record_execution(&module_name, true, None).await {
                        warn!(error = %e, module_name = %module_name, "模块执行记录写入失败");
                    }

                    if let Err(e) = self
                        .storage
                        .create_execution_log(CreateExecutionLogRequest {
                            module_name: module_name.clone(),
                            module_type: "spam_checker".to_string(),
                            event_id: Some(context.event_id.clone()),
                            room_id: Some(context.room_id.clone()),
                            execution_time_ms: execution_time,
                            is_success: true,
                            error_message: None,
                            metadata: Some(serde_json::json!({
                                "result": output.result.as_str(),
                                "score": output.score,
                            })),
                        })
                        .await
                    {
                        warn!(error = %e, module_name = %module_name, "模块执行日志写入失败");
                    }

                    if output.score > final_result.score {
                        final_result = output;
                    }

                    if matches!(final_result.result, SpamCheckResultType::Block | SpamCheckResultType::ShadowBan) {
                        break;
                    }
                }
                Err(e) => {
                    let execution_time = start.elapsed().as_millis() as i64;
                    let error_msg = e.to_string();

                    error!(
                        module_name = %module_name,
                        module_type = %"spam_checker",
                        event_id = %context.event_id,
                        room_id = %context.room_id,
                        execution_time_ms = execution_time,
                        error_message = %error_msg,
                        "Spam checker failed"
                    );

                    if let Err(e) = self.storage.record_execution(&module_name, false, Some(&error_msg)).await {
                        warn!(error = %e, module_name = %module_name, "模块执行记录写入失败");
                    }

                    if let Err(e) = self
                        .storage
                        .create_execution_log(CreateExecutionLogRequest {
                            module_name: module_name.clone(),
                            module_type: "spam_checker".to_string(),
                            event_id: Some(context.event_id.clone()),
                            room_id: Some(context.room_id.clone()),
                            execution_time_ms: execution_time,
                            is_success: false,
                            error_message: Some(error_msg.clone()),
                            metadata: None,
                        })
                        .await
                    {
                        warn!(error = %e, module_name = %module_name, "模块执行日志写入失败");
                    }
                }
            }
        }

        Ok(final_result)
    }

    /// See [`check_third_party_rules`].
    ///
    /// Rules are consulted in registration order and a refusal short-circuits.
    /// A rule that *errors* is treated as a refusal (fail-closed), matching
    /// upstream's "do not accept events if a rule callback raises" contract.
    #[instrument(skip(self))]
    pub async fn check_third_party_rules(
        &self,
        context: &ThirdPartyRuleContext,
    ) -> Result<ThirdPartyRuleOutput, ApiError> {
        // 快照规则列表后立即释放读锁（BE-05），规则执行期间不再持有 registry 读锁。
        let rules = self.registry.read().await.third_party_rules().to_vec();

        if rules.is_empty() {
            return Ok(ThirdPartyRuleOutput { is_allowed: true, reason: None, modified_content: None });
        }

        let mut current_content = context.content.clone();
        let mut allowed = true;
        let mut reason = None;

        for rule in rules {
            let start = Instant::now();
            let rule_name = rule.name().to_string();

            let mut rule_context = context.clone();
            rule_context.content = current_content.clone();

            match rule.check(&rule_context).await {
                Ok(output) => {
                    let execution_time = start.elapsed().as_millis() as i64;

                    if let Err(e) = self
                        .storage
                        .create_third_party_rule_result(CreateThirdPartyRuleRequest {
                            event_id: context.event_id.clone(),
                            room_id: context.room_id.clone(),
                            sender: context.sender.clone(),
                            event_type: context.event_type.clone(),
                            rule_name: rule_name.clone(),
                            is_allowed: output.is_allowed,
                            reason: output.reason.clone(),
                            modified_content: output.modified_content.clone(),
                        })
                        .await
                    {
                        warn!(error = %e, rule_name = %rule_name, "第三方规则结果审计写入失败");
                    }

                    if let Err(e) = self
                        .storage
                        .create_execution_log(CreateExecutionLogRequest {
                            module_name: rule_name.clone(),
                            module_type: "third_party_rule".to_string(),
                            event_id: Some(context.event_id.clone()),
                            room_id: Some(context.room_id.clone()),
                            execution_time_ms: execution_time,
                            is_success: true,
                            error_message: None,
                            metadata: Some(serde_json::json!({
                                "allowed": output.is_allowed,
                            })),
                        })
                        .await
                    {
                        warn!(error = %e, rule_name = %rule_name, "模块执行日志写入失败");
                    }

                    if !output.is_allowed {
                        allowed = false;
                        reason = output.reason;
                        break;
                    }

                    if let Some(modified) = output.modified_content {
                        current_content = modified;
                    }
                }
                Err(e) => {
                    let execution_time = start.elapsed().as_millis() as i64;
                    let error_msg = e.to_string();

                    error!(
                        module_name = %rule_name,
                        module_type = %"third_party_rule",
                        event_id = %context.event_id,
                        room_id = %context.room_id,
                        execution_time_ms = execution_time,
                        error_message = %error_msg,
                        "Third party rule failed"
                    );

                    if let Err(e) = self
                        .storage
                        .create_execution_log(CreateExecutionLogRequest {
                            module_name: rule_name.clone(),
                            module_type: "third_party_rule".to_string(),
                            event_id: Some(context.event_id.clone()),
                            room_id: Some(context.room_id.clone()),
                            execution_time_ms: execution_time,
                            is_success: false,
                            error_message: Some(error_msg),
                            metadata: None,
                        })
                        .await
                    {
                        warn!(error = %e, rule_name = %rule_name, "模块执行日志写入失败");
                    }

                    // Fail-closed: a rule that cannot answer must not be read as
                    // "allow". Upstream Synapse refuses the event when a
                    // `check_event_allowed` callback raises (v1.49.0 #11033), and
                    // so does this gate. The failure is already logged and
                    // persisted; `reason` stays `None` so the detail does not leak
                    // into the client's `403` body.
                    allowed = false;
                    reason = None;
                    break;
                }
            }
        }

        Ok(ThirdPartyRuleOutput {
            is_allowed: allowed,
            reason,
            modified_content: if current_content != context.content { Some(current_content) } else { None },
        })
    }

    /// See [`registry`].
    pub fn registry(&self) -> Arc<tokio::sync::RwLock<ModuleRegistry>> {
        self.registry.clone()
    }

    /// See [`register_spam_checker`].
    pub async fn register_spam_checker(&self, checker: Arc<dyn SpamChecker>) {
        let mut registry = self.registry.write().await;
        registry.register_spam_checker(checker);
    }

    /// See [`register_third_party_rule`].
    pub async fn register_third_party_rule(&self, rule: Arc<dyn ThirdPartyRule>) {
        let mut registry = self.registry.write().await;
        registry.register_third_party_rule(rule);
    }

    /// Register the third-party event admission rules described by
    /// [`ThirdPartyRulesConfig`], as a built-in [`SimpleThirdPartyRule`] per
    /// entry. This is the production wiring of the `check_event_allowed`
    /// trigger: it runs once at service assembly so the gate reported by
    /// [`EventAdmissionGate::has_event_rules`] is truthful from the first event
    /// write.
    ///
    /// An empty `config.rules` (the default) registers nothing, leaving the
    /// admission gate disabled.
    pub async fn register_configured_third_party_rules(&self, config: &ThirdPartyRulesConfig) {
        for configured in &config.rules {
            self.register_third_party_rule(Arc::new(
                SimpleThirdPartyRule::new(&configured.name, configured.blocked_event_types.clone())
                    .with_modification(configured.modification.clone()),
            ))
            .await;
        }
    }

    /// See [`register_password_provider`].
    pub async fn register_password_provider(&self, provider: Arc<dyn PasswordAuthProviderTrait>) {
        let mut registry = self.registry.write().await;
        registry.register_password_provider(provider);
    }

    /// See [`get_spam_check_result`].
    #[instrument(skip(self))]
    pub async fn get_spam_check_result(&self, event_id: &str) -> Result<Option<SpamCheckResult>, ApiError> {
        let result = self
            .storage
            .get_spam_check_result(event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get spam check result", e))?;

        Ok(result)
    }

    /// See [`get_spam_check_results_by_sender`].
    #[instrument(skip(self))]
    pub async fn get_spam_check_results_by_sender(
        &self,
        sender: &str,
        limit: i64,
        cursor: Option<(i64, i64)>,
    ) -> Result<(Vec<SpamCheckResult>, Option<String>), ApiError> {
        let (results, next_batch) = self
            .storage
            .get_spam_check_results_by_sender(sender, limit, cursor)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get spam check results", e))?;

        Ok((results, next_batch))
    }

    /// See [`get_third_party_rule_results`].
    #[instrument(skip(self))]
    pub async fn get_third_party_rule_results(&self, event_id: &str) -> Result<Vec<ThirdPartyRuleResult>, ApiError> {
        let results = self
            .storage
            .get_third_party_rule_results(event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get third party rule results", e))?;

        Ok(results)
    }

    /// Create a password-auth provider row.
    pub async fn create_password_auth_provider(
        &self,
        request: CreatePasswordAuthProviderRequest,
    ) -> Result<PasswordAuthProvider, ApiError> {
        self.storage
            .create_password_auth_provider(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create password auth provider", e))
    }

    /// List password-auth provider rows.
    pub async fn get_password_auth_providers(&self) -> Result<Vec<PasswordAuthProvider>, ApiError> {
        self.storage
            .get_password_auth_providers()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get password auth providers", e))
    }

    /// Create a media callback row.
    pub async fn create_media_callback(&self, request: CreateMediaCallbackRequest) -> Result<MediaCallback, ApiError> {
        self.storage
            .create_media_callback(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create media callback", e))
    }

    /// List enabled media callbacks, optionally filtered by callback type.
    pub async fn get_media_callbacks(&self, callback_type: Option<&str>) -> Result<Vec<MediaCallback>, ApiError> {
        self.storage
            .get_media_callbacks(callback_type)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get media callbacks", e))
    }

    /// Create an account-data callback row.
    pub async fn create_account_data_callback(
        &self,
        request: CreateAccountDataCallbackRequest,
    ) -> Result<AccountDataCallback, ApiError> {
        self.storage
            .create_account_data_callback(request)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to create account data callback", e))
    }

    /// List enabled account-data callbacks.
    pub async fn get_account_data_callbacks(&self) -> Result<Vec<AccountDataCallback>, ApiError> {
        self.storage
            .get_account_data_callbacks()
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get account data callbacks", e))
    }

    /// See [`get_execution_logs`].
    #[instrument(skip(self))]
    pub async fn get_execution_logs(
        &self,
        module_name: &str,
        limit: i64,
        cursor: Option<(i64, i64)>,
    ) -> Result<(Vec<ModuleExecutionLog>, Option<String>), ApiError> {
        self.storage
            .get_execution_logs(module_name, limit, cursor)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get execution logs", e))
    }
}

#[cfg(test)]
mod tests;
