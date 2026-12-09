use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use synapse_cache::CacheManager;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;

use crate::error::ServiceError;

/// The `UiaSession` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiaSession {
    /// The `session_id` field.
    pub session_id: String,
    /// The `user_id` field.
    pub user_id: String,
    /// The `completed` field.
    pub completed: Vec<String>,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The `flows` field.
    pub flows: Vec<UiaFlow>,
}

/// The `UiaFlow` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiaFlow {
    /// The `stages` field.
    pub stages: Vec<String>,
}

/// The `UiaAuthResult` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiaAuthResult {
    /// The `session` field.
    pub session: Option<String>,
    /// The `completed` field.
    pub completed: Vec<String>,
    /// The `flows` field.
    pub flows: Vec<UiaFlow>,
    /// The `params` field.
    pub params: Value,
}

/// 密码阶段失败锁定的策略（WEB-06）。
///
/// UIA 的 `m.login.password` 阶段是「用 access token 换账号口令」的在线验证
/// 入口：持有一个只读令牌的攻击者可以借此无限次猜密码。路由层已有
/// `login_lockout`，但 UIA 在服务层执行、拿不到客户端 IP，因此这里用
/// **按账号** 的固定窗口计数器兜底 —— 无论攻击者换多少个出口，单个账号的
/// 在线尝试次数都被 `threshold` 限死。
#[derive(Debug, Clone, Copy)]
pub struct PasswordLockoutPolicy {
    /// 总开关（对应 `security.login_lockout_enabled`）。
    pub enabled: bool,
    /// 窗口内允许的失败次数（对应 `security.login_failure_lockout_threshold`）。
    pub threshold: u32,
    /// 计数窗口 = 锁定时长（对应 `security.login_lockout_duration_seconds`）。
    pub window_secs: u64,
}

impl PasswordLockoutPolicy {
    /// 从 `security` 配置派生，口径与路由层登录锁定保持一致。
    pub fn from_security(security: &synapse_common::config::SecurityConfig) -> Self {
        Self {
            enabled: security.login_lockout_enabled,
            threshold: security.login_failure_lockout_threshold.max(1),
            window_secs: security.login_lockout_duration_seconds.max(1),
        }
    }
}

/// The `UiaService` struct.
pub struct UiaService {
    cache: Arc<CacheManager>,
    session_timeout_secs: i64,
    password_lockout: Option<PasswordLockoutPolicy>,
}

impl UiaService {
    /// See [`new`].
    pub fn new(cache: Arc<CacheManager>, session_timeout_secs: i64) -> Self {
        Self { cache, session_timeout_secs, password_lockout: None }
    }

    /// 启用密码阶段的失败锁定（生产装配必须调用；测试可保持关闭）。
    pub fn with_password_lockout(mut self, policy: PasswordLockoutPolicy) -> Self {
        self.password_lockout = Some(policy);
        self
    }

    /// UIA flows offered when no more specific flow set applies.
    ///
    /// `m.login.email.identity` / `m.login.msisdn` are deliberately absent.
    /// A threepid UIA stage is only safe when the submitted `sid` is proven to
    /// belong to a validated, unexpired session for this account, and the
    /// threepid store exposes no such lookup without the email token. Offering
    /// the stage would therefore let any access token complete UIA without a
    /// password. Password (and login token where applicable) are the only
    /// proof-of-possession stages this server can actually verify.
    pub fn get_default_flows() -> Vec<UiaFlow> {
        vec![
            UiaFlow { stages: vec!["m.login.password".to_string()] },
            UiaFlow { stages: vec!["m.login.token".to_string()] },
        ]
    }

    /// Password-only flows for password changes.
    pub fn get_password_change_flows() -> Vec<UiaFlow> {
        vec![UiaFlow { stages: vec!["m.login.password".to_string()] }]
    }

    /// Password-only flows for device deletion.
    pub fn get_delete_device_flows() -> Vec<UiaFlow> {
        vec![UiaFlow { stages: vec!["m.login.password".to_string()] }]
    }

    /// Password-only flows for account deactivation.
    pub fn get_deactivate_account_flows() -> Vec<UiaFlow> {
        vec![UiaFlow { stages: vec!["m.login.password".to_string()] }]
    }

    /// UIA flows accepted by `POST /_matrix/client/v1/login/get_token`.
    ///
    /// A login token must not be usable to mint another login token, so the
    /// `m.login.token` stage is deliberately excluded here.
    pub fn get_login_token_flows() -> Vec<UiaFlow> {
        vec![UiaFlow { stages: vec!["m.login.password".to_string()] }]
    }

    /// UIA flows accepted by the 3PID endpoints (`POST /account/3pid`,
    /// `/account/3pid/add`, `/account/3pid/bind`).
    ///
    /// The `sid` proves control of the address, not of the account: without
    /// UIA a stolen access token alone would be enough to attach a new 3PID.
    pub fn get_add_threepid_flows() -> Vec<UiaFlow> {
        vec![UiaFlow { stages: vec!["m.login.password".to_string()] }]
    }

    /// Password-only flows for cross-signing key replacement.
    pub fn get_cross_signing_flows() -> Vec<UiaFlow> {
        vec![UiaFlow { stages: vec!["m.login.password".to_string()] }]
    }

    /// See [`create_session`].
    pub async fn create_session(&self, user_id: &str, flows: Vec<UiaFlow>) -> UiaSession {
        let session_id = uuid::Uuid::new_v4().to_string();
        let session = UiaSession {
            session_id: session_id.clone(),
            user_id: user_id.to_string(),
            completed: Vec::new(),
            created_ts: current_timestamp_millis(),
            flows,
        };
        let key = format!("uia:session:{session_id}");
        if let Err(e) = self.cache.set(&key, &session, self.session_timeout_secs as u64).await {
            tracing::warn!(session_id = %session_id, error = %e, "Failed to persist UIA session to cache");
        }
        session
    }

    /// See [`get_session`].
    pub async fn get_session(&self, session_id: &str) -> Option<UiaSession> {
        let key = format!("uia:session:{session_id}");
        self.cache.get(&key).await.ok().flatten()
    }

    /// See [`complete_stage`].
    pub async fn complete_stage(&self, session_id: &str, stage: &str) -> Option<UiaSession> {
        let key = format!("uia:session:{session_id}");
        let mut session: UiaSession = self.cache.get(&key).await.ok().flatten()?;

        if !session.completed.contains(&stage.to_string()) {
            session.completed.push(stage.to_string());
        }

        if let Err(e) = self.cache.set(&key, &session, self.session_timeout_secs as u64).await {
            tracing::warn!(session_id = %session_id, stage = %stage, error = %e, "Failed to persist UIA session stage completion to cache");
        }
        Some(session)
    }

    /// See [`remove_session`].
    pub async fn remove_session(&self, session_id: &str) {
        let key = format!("uia:session:{session_id}");
        self.cache.delete(&key).await;
    }

    /// See [`is_session_complete`].
    pub fn is_session_complete(&self, session: &UiaSession) -> bool {
        for flow in &session.flows {
            if flow.stages.iter().all(|stage| session.completed.contains(stage)) {
                return true;
            }
        }
        false
    }

    /// See [`build_uia_response`].
    pub fn build_uia_response(&self, session: &UiaSession, errcode: &str, error: &str) -> Value {
        let flows: Vec<Value> = session.flows.iter().map(|f| json!({ "stages": f.stages })).collect();

        // No offered stage requires extra params to complete: 3PID stages are
        // not advertised (see `get_default_flows`).
        let params = serde_json::Map::new();

        json!({
            "errcode": errcode,
            "error": error,
            "flows": flows,
            "params": params,
            "session": session.session_id,
            "completed": session.completed
        })
    }

    /// See [`validate_auth`].
    pub async fn validate_auth(
        &self,
        auth: &Value,
        user_id: &str,
        flows: Vec<UiaFlow>,
    ) -> Result<UiaAuthResult, Value> {
        let auth_type = auth.get("type").and_then(|v| v.as_str());

        let session_id = auth.get("session").and_then(|v| v.as_str());

        let mut session = if let Some(sid) = session_id {
            match self.get_session(sid).await {
                Some(s) if s.user_id == user_id => s,
                Some(_) => {
                    let new_session = self.create_session(user_id, flows).await;
                    return Err(self.build_uia_response(
                        &new_session,
                        "M_FORBIDDEN",
                        "Session belongs to a different user",
                    ));
                }
                None => {
                    let new_session = self.create_session(user_id, flows).await;
                    return Err(self.build_uia_response(&new_session, "M_UNKNOWN", "Unknown or expired session"));
                }
            }
        } else {
            let new_session = self.create_session(user_id, flows).await;
            return Err(self.build_uia_response(
                &new_session,
                "M_UIA_REQUIRED",
                "User-Interactive Authentication required",
            ));
        };

        let stage = match auth_type {
            Some(t) => t.to_string(),
            None => {
                return Err(self.build_uia_response(
                    &session,
                    "M_UIA_REQUIRED",
                    "User-Interactive Authentication required",
                ));
            }
        };

        let valid_stages: Vec<String> = session.flows.iter().flat_map(|f| f.stages.iter().cloned()).collect();

        if !valid_stages.contains(&stage) {
            return Err(self.build_uia_response(
                &session,
                "M_INVALID_PARAM",
                &format!("Unsupported auth type: {stage}"),
            ));
        }

        if session.completed.contains(&stage) {
            if self.is_session_complete(&session) {
                self.remove_session(&session.session_id).await;
                return Ok(UiaAuthResult {
                    session: None,
                    completed: session.completed.clone(),
                    flows: session.flows,
                    params: json!({}),
                });
            }
            return Err(self.build_uia_response(
                &session,
                "M_UIA_REQUIRED",
                "Additional authentication stages required",
            ));
        }

        session = self.complete_stage(&session.session_id, &stage).await.unwrap_or(session);

        if self.is_session_complete(&session) {
            self.remove_session(&session.session_id).await;
            return Ok(UiaAuthResult {
                session: None,
                completed: session.completed.clone(),
                flows: session.flows,
                params: json!({}),
            });
        }

        Err(self.build_uia_response(&session, "M_UIA_REQUIRED", "Additional authentication stages required"))
    }

    /// See [`verify_password_stage`].
    pub async fn verify_password_stage(
        &self,
        auth: &Value,
        user_id: &str,
        credential_auth: &Arc<dyn crate::auth::CredentialAuth>,
    ) -> Result<(), ApiError> {
        let password = auth
            .get("password")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::bad_request("Password required for m.login.password".to_string()))?;

        let identifier_user = auth
            .get("identifier")
            .and_then(|i| i.get("user"))
            .and_then(|v| v.as_str())
            .or_else(|| auth.get("user").and_then(|v| v.as_str()))
            .or_else(|| auth.get("user_id").and_then(|v| v.as_str()))
            .unwrap_or(user_id);

        // Resolve localpart to fully-qualified Matrix ID per spec.
        // The `identifier.user` field may be a localpart (e.g. "alice")
        // or a full MXID (e.g. "@alice:server.com").
        let resolved_user_id = if identifier_user.starts_with('@') {
            identifier_user.to_string()
        } else {
            // Extract server_name from the authenticated user_id
            let server_name = user_id.rsplit_once(':').map_or("localhost", |(_, s)| s);
            format!("@{}:{}", identifier_user, server_name)
        };

        if resolved_user_id != user_id {
            return Err(ApiError::forbidden("User mismatch".to_string()));
        }

        // WEB-06: UIA 密码阶段同样是「在线猜密码」入口，必须先查锁定再验哈希。
        // 键只按账号聚合：服务层没有客户端 IP，但单账号的尝试次数因此有上限，
        // 换多少出口都无法放大。
        let lockout_key = format!("uia_pw_fail:{user_id}");
        if let Some(policy) = self.password_lockout {
            if policy.enabled {
                // 读的是共享计数器：Redis 出错时必须拒绝（503）。普通 `get` 会把后端
                // 错误压成 `Ok(None)`，等于把故障当成「没有失败记录」后继续验口令。
                let count = match self.cache.get_counter(&lockout_key).await {
                    Ok(count) => count,
                    Err(e) => {
                        tracing::error!(
                            target: "uia",
                            user_id,
                            error = %e,
                            "UIA password stage refused: lockout backend unavailable"
                        );
                        return Err(ApiError::service_unavailable(
                            "User-interactive auth temporarily unavailable: password lockout backend offline",
                        ));
                    }
                };
                if count.is_some_and(|count| count >= u64::from(policy.threshold)) {
                    return Err(ApiError::rate_limited_with_retry(policy.window_secs * 1000));
                }
            }
        }

        // Only verify password hash without creating a new session/device
        match credential_auth.verify_user_credentials(user_id, password).await {
            Ok(()) => {
                if let Some(policy) = self.password_lockout {
                    if policy.enabled {
                        self.cache.delete(&lockout_key).await;
                    }
                }
                Ok(())
            }
            Err(_) => {
                if let Some(policy) = self.password_lockout {
                    if policy.enabled {
                        // 口令已经校验失败，请求无论如何都会被拒；计数器写不进去时
                        // 只需留下「这次失败未被共享计数器记下」的痕迹。
                        match self.cache.increment_counter(&lockout_key, policy.window_secs).await {
                            Ok(count) if count == u64::from(policy.threshold) => tracing::warn!(
                                target: "uia",
                                user_id = user_id,
                                count,
                                "UIA password failure threshold reached; further attempts are rate limited"
                            ),
                            Ok(_) => {}
                            Err(e) => tracing::error!(
                                target: "uia",
                                user_id = user_id,
                                error = %e,
                                "UIA password failure NOT counted: lockout backend error"
                            ),
                        }
                    }
                }
                Err(ApiError::forbidden("Invalid password".to_string()))
            }
        }
    }

    /// Verify `m.login.token` UIA stage.
    ///
    /// Validates that the token is present and that the transaction ID is
    /// provided. Full token verification against stored login tokens is
    /// performed when a token storage reference is available.
    pub async fn verify_token_stage(
        &self,
        auth: &Value,
        user_id: &str,
        token_auth: &Arc<dyn crate::auth::TokenAuth>,
    ) -> Result<(), ApiError> {
        let token = auth
            .get("token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ApiError::bad_request("Token required for m.login.token".to_string()))?;

        let txn_id = auth.get("txn_id").and_then(|v| v.as_str()).unwrap_or("");

        if txn_id.is_empty() {
            return Err(ApiError::bad_request("Transaction ID required".to_string()));
        }

        // Verify the token is valid and belongs to the user.
        // In the UIA context, the token is typically a login token issued
        // during the m.login.token registration/login flow.
        match token_auth.validate_token(token).await {
            Ok((token_user_id, _, _, _, _, _)) => {
                if token_user_id != user_id {
                    return Err(ApiError::forbidden("Token belongs to a different user".to_string()));
                }
            }
            Err(_) => {
                return Err(ApiError::forbidden("Invalid or expired token".to_string()));
            }
        }

        tracing::info!(
            target: "uia",
            user_id = user_id,
            "m.login.token stage accepted"
        );

        Ok(())
    }

    /// See [`cleanup_expired_sessions`].
    pub fn cleanup_expired_sessions(&self) -> Result<(), ServiceError> {
        Ok(())
    }

    /// Perform full UIA verification for a route handler.
    ///
    /// This consolidates the common pattern shared by UIA-protected endpoints:
    /// 1. If no `auth` field → create session, return 401 with M_UIA_REQUIRED
    /// 2. Call `validate_auth` → if error, return 401 with UIA response
    /// 3. Dispatch to `verify_password_stage` / `verify_token_stage` based on auth_type
    /// 4. Return `Ok(())` if all verification passes
    ///
    /// Returns `Err(Value)` with the JSON body for a 401 response on auth failure.
    pub async fn require_uia(
        &self,
        auth: Option<&Value>,
        user_id: &str,
        flows: Vec<UiaFlow>,
        token_auth: &Arc<dyn crate::auth::TokenAuth>,
        credential_auth: &Arc<dyn crate::auth::CredentialAuth>,
    ) -> Result<(), Value> {
        let auth_val = match auth {
            None => {
                let session = self.create_session(user_id, flows).await;
                return Err(self.build_uia_response(
                    &session,
                    "M_UIA_REQUIRED",
                    "User-Interactive Authentication required",
                ));
            }
            Some(v) => v,
        };

        // Validate UIA session and stage
        self.validate_auth(auth_val, user_id, flows.clone()).await?;

        // Verify the specific auth type
        let auth_type = auth_val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match auth_type {
            "m.login.password" => {
                if let Err(e) = self.verify_password_stage(auth_val, user_id, credential_auth).await {
                    let session = self.create_session(user_id, flows).await;
                    return Err(self.build_uia_response(&session, "M_FORBIDDEN", &e.to_string()));
                }
            }
            "m.login.token" => {
                if let Err(e) = self.verify_token_stage(auth_val, user_id, token_auth).await {
                    let session = self.create_session(user_id, flows).await;
                    return Err(self.build_uia_response(&session, "M_FORBIDDEN", &e.to_string()));
                }
            }
            _ => {
                let session = self.create_session(user_id, flows).await;
                return Err(self.build_uia_response(
                    &session,
                    "M_INVALID_PARAM",
                    &format!("Unsupported auth type: {auth_type}"),
                ));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "uia_service_tests.rs"]
mod tests;
