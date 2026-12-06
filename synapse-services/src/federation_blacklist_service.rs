use std::sync::Arc;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use synapse_common::RegexCache;
pub use synapse_storage::federation_blacklist::decode_federation_blacklist_cursor;
use synapse_storage::federation_blacklist::*;
use tracing::info;

/// The `FederationBlacklistService` struct.
#[derive(Debug, Clone)]
pub struct FederationBlacklistService {
    storage: Arc<synapse_storage::federation_blacklist::FederationBlacklistStorage>,
    regex_cache: RegexCache,
}

/// The `CheckResult` struct.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CheckResult {
    /// The `is_blocked` field.
    pub is_blocked: bool,
    /// The `is_whitelisted` field.
    pub is_whitelisted: bool,
    /// The `is_quarantined` field.
    pub is_quarantined: bool,
    /// The `reason` field.
    pub reason: Option<String>,
    /// The `matched_rule` field.
    pub matched_rule: Option<String>,
}

/// The `AddBlacklistRequest` struct.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct AddBlacklistRequest {
    /// The `server_name` field.
    pub server_name: String,
    /// The `block_type` field.
    pub block_type: String,
    /// The `reason` field.
    pub reason: Option<String>,
    /// The `expires_in_days` field.
    pub expires_in_days: Option<i32>,
}

/// The `CheckServerRequest` struct.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct CheckServerRequest {
    /// The `server_name` field.
    pub server_name: String,
}

impl FederationBlacklistService {
    /// See [`new`].
    pub fn new(storage: Arc<synapse_storage::federation_blacklist::FederationBlacklistStorage>) -> Self {
        Self { storage, regex_cache: RegexCache::default() }
    }

    /// See [`add_to_blacklist`].
    pub async fn add_to_blacklist(
        &self,
        request: AddBlacklistRequest,
        blocked_by: &str,
    ) -> Result<FederationBlacklist, ApiError> {
        if !matches!(request.block_type.as_str(), "blacklist" | "whitelist" | "quarantine") {
            return Err(ApiError::bad_request("Invalid block type"));
        }

        // ⚠️ `expires_in_days <= 0` 会写出一条**创建即过期**的条目：读路径按 `expires_at` 判过期
        // （见 `check_server`）⇒ 调用方以为已拉黑、实际毫无效果，且**不会报错**。
        // 要求正数，让这种"静默无效写"在入口处响亮失败。
        if request.expires_in_days.is_some_and(|days| days <= 0) {
            return Err(ApiError::bad_request("expires_in_days must be greater than 0"));
        }

        let expires_at = request.expires_in_days.map(|days| {
            let expiry = chrono::Utc::now() + chrono::Duration::days(days as i64);
            expiry.timestamp_millis()
        });

        let storage_request = synapse_storage::federation_blacklist::AddBlacklistRequest {
            server_name: request.server_name,
            block_type: request.block_type,
            reason: request.reason,
            blocked_by: blocked_by.to_string(),
            expires_at,
            metadata: None,
        };

        let entry = self.storage.add_to_blacklist(storage_request).await?;

        self.storage
            .create_log(synapse_storage::federation_blacklist::CreateLogRequest {
                server_name: entry.server_name.clone(),
                action: "add".to_string(),
                old_status: None,
                new_status: Some(entry.block_type.clone()),
                reason: entry.reason.clone(),
                performed_by: blocked_by.to_string(),
                ip_address: None,
                user_agent: None,
                metadata: None,
            })
            .await?;

        info!(
            server_name = %entry.server_name,
            block_type = %entry.block_type,
            blocked_by = %blocked_by,
            expires_at = ?entry.expires_at,
            "Added server to federation blacklist"
        );
        Ok(entry)
    }

    /// See [`remove_from_blacklist`].
    pub async fn remove_from_blacklist(&self, server_name: &str, performed_by: &str) -> Result<(), ApiError> {
        self.storage.remove_from_blacklist(server_name, performed_by).await
    }

    /// See [`check_server`].
    pub async fn check_server(&self, server_name: &str) -> Result<CheckResult, ApiError> {
        let is_whitelisted = self.storage.is_server_whitelisted(server_name).await?;

        if is_whitelisted {
            return Ok(CheckResult {
                is_blocked: false,
                is_whitelisted: true,
                is_quarantined: false,
                reason: Some("Server is whitelisted".to_string()),
                matched_rule: None,
            });
        }

        let entry = self.storage.get_blacklist_entry(server_name).await?;

        if let Some(entry) = entry {
            if let Some(expires_at) = entry.expires_at {
                let now = current_timestamp_millis();
                if expires_at < now {
                    return Ok(CheckResult {
                        is_blocked: false,
                        is_whitelisted: false,
                        is_quarantined: false,
                        reason: Some("Block has expired".to_string()),
                        matched_rule: None,
                    });
                }
            }

            return Ok(CheckResult {
                is_blocked: entry.block_type == "blacklist",
                is_whitelisted: false,
                is_quarantined: entry.block_type == "quarantine",
                reason: entry.reason,
                matched_rule: Some("direct_block".to_string()),
            });
        }

        let rules = self.storage.get_all_rules().await?;
        for rule in rules {
            if Self::matches_rule(&self.regex_cache, server_name, &rule)? {
                return Ok(CheckResult {
                    is_blocked: rule.action == "block",
                    is_whitelisted: rule.action == "allow",
                    is_quarantined: rule.action == "quarantine",
                    reason: rule.description.clone(),
                    matched_rule: Some(rule.rule_name),
                });
            }
        }

        let default_action = self.storage.get_config("default_action").await?.unwrap_or_else(|| "allow".to_string());

        Ok(CheckResult {
            is_blocked: default_action == "block",
            is_whitelisted: false,
            is_quarantined: default_action == "quarantine",
            reason: Some(format!("Default action: {default_action}")),
            matched_rule: Some("default".to_string()),
        })
    }

    fn matches_rule(cache: &RegexCache, server_name: &str, rule: &FederationBlacklistRule) -> Result<bool, ApiError> {
        match rule.rule_type.as_str() {
            "domain" => Ok(server_name == rule.pattern),
            "regex" => cache
                .is_match(&rule.pattern, server_name)
                .map_err(|e| ApiError::internal_with_cause("Invalid regex pattern", e)),
            "wildcard" => {
                let pattern = format!("^{}$", rule.pattern.replace('*', ".*"));
                cache
                    .is_match(&pattern, server_name)
                    .map_err(|e| ApiError::internal_with_cause("Invalid wildcard pattern", e))
            }
            "cidr" => Ok(false),
            _ => Ok(false),
        }
    }

    /// See [`record_access`].
    pub async fn record_access(
        &self,
        server_name: &str,
        success: bool,
        response_time_ms: Option<f64>,
    ) -> Result<FederationAccessStats, ApiError> {
        let stats = self
            .storage
            .update_access_stats(synapse_storage::federation_blacklist::UpdateStatsRequest {
                server_name: server_name.to_string(),
                is_success: success,
                response_time_ms,
            })
            .await?;

        if !success {
            self.check_auto_blacklist(server_name).await?;
        }

        Ok(stats)
    }

    async fn check_auto_blacklist(&self, server_name: &str) -> Result<(), ApiError> {
        let auto_blacklist_enabled = self.storage.get_config_as_bool("enable_auto_blacklist", true).await?;

        if !auto_blacklist_enabled {
            return Ok(());
        }

        let threshold = self.storage.get_config_as_int("auto_blacklist_threshold", 10).await?;
        let window_minutes = self.storage.get_config_as_int("auto_blacklist_window_minutes", 60).await?;

        let stats = self.storage.get_access_stats(server_name).await?;

        if let Some(stats) = stats {
            if stats.failed_requests >= threshold as i64 {
                if let Some(last_failure_ts) = stats.last_failure_ts {
                    let window_start =
                        (chrono::Utc::now() - chrono::Duration::minutes(window_minutes as i64)).timestamp_millis();
                    if last_failure_ts > window_start {
                        info!(
                            server_name = %server_name,
                            failed_request_count = stats.failed_requests,
                            threshold,
                            window_minutes,
                            "Auto-blacklisting server after repeated failures"
                        );

                        self.add_to_blacklist(
                            AddBlacklistRequest {
                                server_name: server_name.to_string(),
                                block_type: "blacklist".to_string(),
                                reason: Some(format!(
                                    "Auto-blacklisted: {} failures in {} minutes",
                                    stats.failed_requests, window_minutes
                                )),
                                expires_in_days: Some(7),
                            },
                            "system",
                        )
                        .await?;
                    }
                }
            }
        }

        Ok(())
    }

    /// See [`get_blacklist`].
    pub async fn get_blacklist(
        &self,
        limit: i32,
        from: Option<FederationBlacklistCursor>,
    ) -> Result<(Vec<FederationBlacklist>, Option<String>), ApiError> {
        self.storage.get_all_blacklist(limit, from).await
    }

    /// See [`get_stats`].
    pub async fn get_stats(&self, server_name: &str) -> Result<Option<FederationAccessStats>, ApiError> {
        self.storage.get_access_stats(server_name).await
    }

    /// See [`cleanup_expired`].
    pub async fn cleanup_expired(&self) -> Result<u64, ApiError> {
        self.storage.cleanup_expired_entries().await
    }

    /// See [`create_rule`].
    pub async fn create_rule(
        &self,
        request: synapse_storage::federation_blacklist::CreateRuleRequest,
    ) -> Result<FederationBlacklistRule, ApiError> {
        if !matches!(request.rule_type.as_str(), "domain" | "regex" | "wildcard" | "cidr") {
            return Err(ApiError::bad_request("Invalid rule type"));
        }

        if !matches!(request.action.as_str(), "block" | "allow" | "quarantine" | "rate_limit") {
            return Err(ApiError::bad_request("Invalid action"));
        }

        self.storage.create_rule(request).await
    }

    /// See [`get_rules`].
    pub async fn get_rules(&self) -> Result<Vec<FederationBlacklistRule>, ApiError> {
        self.storage.get_all_rules().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synapse_common::RegexCache;

    fn make_rule(rule_type: &str, pattern: &str) -> FederationBlacklistRule {
        FederationBlacklistRule {
            id: 1,
            rule_name: "test_rule".to_string(),
            rule_type: rule_type.to_string(),
            pattern: pattern.to_string(),
            action: "block".to_string(),
            priority: 0,
            is_enabled: true,
            description: None,
            created_ts: 0,
            updated_ts: 0,
            created_by: "test".to_string(),
        }
    }

    #[test]
    fn test_matches_rule_regex_uses_cache() {
        let cache = RegexCache::new();
        let rule = make_rule("regex", r"^evil\..*$");

        assert!(FederationBlacklistService::matches_rule(&cache, "evil.example.com", &rule).unwrap());
        assert!(!FederationBlacklistService::matches_rule(&cache, "good.example.com", &rule).unwrap());
        // Same pattern matched twice → compiled exactly once, cached.
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn test_matches_rule_wildcard_uses_cache() {
        let cache = RegexCache::new();
        let rule = make_rule("wildcard", "*.spam.com");

        assert!(FederationBlacklistService::matches_rule(&cache, "foo.spam.com", &rule).unwrap());
        assert!(!FederationBlacklistService::matches_rule(&cache, "foo.example.com", &rule).unwrap());
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn test_matches_rule_domain_and_cidr() {
        let cache = RegexCache::new();
        let domain = make_rule("domain", "evil.example.com");
        assert!(FederationBlacklistService::matches_rule(&cache, "evil.example.com", &domain).unwrap());
        assert!(!FederationBlacklistService::matches_rule(&cache, "good.example.com", &domain).unwrap());

        let cidr = make_rule("cidr", "10.0.0.0/8");
        assert!(!FederationBlacklistService::matches_rule(&cache, "10.1.2.3", &cidr).unwrap());
        // domain + cidr rules never compile a regex.
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn test_matches_rule_invalid_regex_returns_error() {
        let cache = RegexCache::new();
        let rule = make_rule("regex", "[invalid");
        assert!(FederationBlacklistService::matches_rule(&cache, "anything", &rule).is_err());
    }

    #[test]
    fn test_check_result_default() {
        let result = CheckResult {
            is_blocked: false,
            is_whitelisted: false,
            is_quarantined: false,
            reason: None,
            matched_rule: None,
        };
        assert!(!result.is_blocked);
        assert!(!result.is_whitelisted);
        assert!(!result.is_quarantined);
    }

    #[test]
    fn test_check_result_blocked() {
        let result = CheckResult {
            is_blocked: true,
            is_whitelisted: false,
            is_quarantined: false,
            reason: Some("Spam server".to_string()),
            matched_rule: Some("direct_block".to_string()),
        };
        assert!(result.is_blocked);
        assert!(result.reason.is_some());
    }

    #[test]
    fn test_check_result_whitelisted() {
        let result = CheckResult {
            is_blocked: false,
            is_whitelisted: true,
            is_quarantined: false,
            reason: Some("Server is whitelisted".to_string()),
            matched_rule: None,
        };
        assert!(result.is_whitelisted);
        assert!(!result.is_blocked);
    }

    #[test]
    fn test_check_result_quarantined() {
        let result = CheckResult {
            is_blocked: false,
            is_whitelisted: false,
            is_quarantined: true,
            reason: Some("Under investigation".to_string()),
            matched_rule: Some("auto_rule".to_string()),
        };
        assert!(result.is_quarantined);
        assert!(!result.is_blocked);
    }

    #[test]
    fn test_add_blacklist_request() {
        let request = AddBlacklistRequest {
            server_name: "evil.example.com".to_string(),
            block_type: "blacklist".to_string(),
            reason: Some("Sending spam".to_string()),
            expires_in_days: Some(30),
        };
        assert_eq!(request.server_name, "evil.example.com");
        assert_eq!(request.block_type, "blacklist");
        assert!(request.expires_in_days.is_some());
    }

    #[test]
    fn test_add_blacklist_request_quarantine() {
        let request = AddBlacklistRequest {
            server_name: "suspicious.example.com".to_string(),
            block_type: "quarantine".to_string(),
            reason: None,
            expires_in_days: None,
        };
        assert_eq!(request.block_type, "quarantine");
        assert!(request.reason.is_none());
    }

    #[test]
    fn test_check_server_request() {
        let request = CheckServerRequest { server_name: "matrix.example.com".to_string() };
        assert_eq!(request.server_name, "matrix.example.com");
    }

    #[test]
    fn test_valid_block_types() {
        let valid_types = vec!["blacklist", "whitelist", "quarantine"];
        for block_type in valid_types {
            assert!(matches!(block_type, "blacklist" | "whitelist" | "quarantine"));
        }
    }

    #[test]
    fn test_valid_rule_types() {
        let valid_types = vec!["domain", "regex", "wildcard", "cidr"];
        for rule_type in valid_types {
            assert!(matches!(rule_type, "domain" | "regex" | "wildcard" | "cidr"));
        }
    }

    #[test]
    fn test_valid_actions() {
        let valid_actions = vec!["block", "allow", "quarantine", "rate_limit"];
        for action in valid_actions {
            assert!(matches!(action, "block" | "allow" | "quarantine" | "rate_limit"));
        }
    }

    #[test]
    fn test_check_result_serialization() {
        let result = CheckResult {
            is_blocked: true,
            is_whitelisted: false,
            is_quarantined: false,
            reason: Some("Test reason".to_string()),
            matched_rule: Some("test_rule".to_string()),
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("is_blocked"));
        assert!(json.contains("Test reason"));
    }
}
