//! 客户端访问控制后台任务：`token_signing` 应急轮换对账与过期 Token 绑定清理。

use super::*;

use std::sync::Arc;
use std::time::Duration;

use synapse_common::auth_secrets_runtime;
use synapse_common::server_metrics::global_server_metrics;
use synapse_storage::audit::{AuditEventStorage, CreateAuditEventRequest};
use synapse_storage::token_signing_state::{TokenSigningRotationOutcome, TokenSigningStateStorage};
use synapse_storage::ClientAccessStorage;

/// 全局登出标记 TTL，与 `synapse_services::auth::TOKEN_CACHE_TTL_SECS`（300s）保持一致。
const EMERGENCY_LOGOUT_MARKER_TTL_SECS: u64 = 300;

/// 刷新“残留旧 kid 绑定”指标：统计 signing_kid 已不在当前密钥环中的绑定数。
pub(super) async fn refresh_old_kid_binding_gauge(pool: &sqlx::PgPool) {
    let configured_kids = auth_secrets_runtime::token_signing_configured_kids();
    if configured_kids.is_empty() {
        return;
    }
    match sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "count!" FROM token_client_bindings
         WHERE signing_kid IS NOT NULL AND NOT (signing_kid = ANY($1::TEXT[]))"#,
        &configured_kids
    )
    .fetch_one(pool)
    .await
    {
        Ok(count) => {
            if let Some(metrics) = global_server_metrics() {
                metrics.update_client_access_old_kid_bindings(count);
            }
        }
        Err(error) => {
            tracing::warn!(%error, "failed to measure residual old-kid client bindings");
        }
    }
}

impl SynapseServer {
    /// 启动时核对 `auth_secrets.token_signing` 生效的 `active_kid`。
    ///
    /// - 未配置 `token_signing`：直接返回，行为与既有 HS256 完全一致；
    /// - 正常轮换（旧 `active_kid` 仍在密钥环）：只更新记录，旧会话继续有效；
    /// - 仅移除非 active 旧 `kid`：定向清理该 `kid` 的绑定与关联 Token 缓存；
    /// - 应急轮换（旧 `active_kid` 已从密钥环移除）：吊销全部会话与绑定、清理缓存并写审计。
    pub(super) async fn reconcile_token_signing_key_state(&self) {
        let Some(active_kid) = auth_secrets_runtime::token_signing_active_kid() else {
            return;
        };
        let configured_kids = auth_secrets_runtime::token_signing_configured_kids();
        let pool = self.app_state.services.database_pool();
        let storage = TokenSigningStateStorage::new((*pool).clone());
        match storage.reconcile_active_kid(&active_kid, &configured_kids, current_timestamp_millis()).await {
            Ok(outcome) if outcome.emergency_rotation => {
                if let Some(metrics) = global_server_metrics() {
                    metrics.record_client_access_key_rotation("emergency");
                }
                self.apply_token_signing_emergency_rotation(pool.clone(), &outcome).await;
            }
            Ok(outcome) if !outcome.removed_kids.is_empty() || outcome.previous_active_kid.is_some() => {
                self.apply_token_signing_rotation_changes(&pool, &active_kid, &outcome).await;
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "token_signing key rotation state reconciliation failed");
            }
        }
        refresh_old_kid_binding_gauge(pool.as_ref()).await;
    }

    /// 应用非应急的密钥环变更：清理被移除 kid 的绑定/撤销缓存，并记录审计。
    async fn apply_token_signing_rotation_changes(
        &self,
        pool: &Arc<sqlx::PgPool>,
        active_kid: &str,
        outcome: &TokenSigningRotationOutcome,
    ) {
        let cache = self.app_state.services.core.cache.clone();
        if !outcome.removed_kids.is_empty() {
            for binding_hash in &outcome.binding_hashes {
                cache.delete(&format!("client:binding:{binding_hash}")).await;
            }
            for token_hash in &outcome.revocation_hashes {
                cache.delete(&format!("token:revocation_ok:{token_hash}")).await;
            }
            let now_ms = current_timestamp_millis();
            let request_id = format!("startup:{now_ms}");
            tracing::warn!(
                target: "security_audit",
                event = "token_signing_kid_removed",
                request_id = %request_id,
                user_id = "system:auth_secrets",
                install_id = "none",
                kid = %active_kid,
                removed_kids = %outcome.removed_kids.join(","),
                deleted_bindings = outcome.deleted_bindings,
                revoked_access_tokens = outcome.revoked_access_tokens,
                revoked_refresh_tokens = outcome.revoked_refresh_tokens,
                "token_signing old kid removed; revoked bound sessions signed by removed kid"
            );
            let request = CreateAuditEventRequest {
                actor_id: "system:auth_secrets".to_string(),
                action: "auth_secrets.token_signing.kid_removed".to_string(),
                resource_type: "token_signing".to_string(),
                resource_id: outcome.removed_kids.join(","),
                result: "success".to_string(),
                request_id,
                details: Some(serde_json::json!({
                    "new_active_kid": active_kid,
                    "removed_kids": outcome.removed_kids,
                    "deleted_bindings": outcome.deleted_bindings,
                    "revoked_access_tokens": outcome.revoked_access_tokens,
                    "revoked_refresh_tokens": outcome.revoked_refresh_tokens,
                })),
            };
            let audit = AuditEventStorage::new(pool);
            if let Err(error) = audit.create_event(&uuid::Uuid::new_v4().to_string(), now_ms, &request).await {
                tracing::warn!(%error, "failed to write token_signing kid removal audit event");
            }
        }
        if let Some(previous) = &outcome.previous_active_kid {
            if let Some(metrics) = global_server_metrics() {
                metrics.record_client_access_key_rotation("normal");
            }
            let now_ms = current_timestamp_millis();
            let request_id = format!("startup:{now_ms}");
            tracing::info!(
                target: "security_audit",
                event = "token_signing_normal_rotation",
                request_id = %request_id,
                user_id = "system:auth_secrets",
                install_id = "none",
                kid = %active_kid,
                old_kid = %previous,
                "token_signing active kid rotated; old kid remains in key ring"
            );
            let request = CreateAuditEventRequest {
                actor_id: "system:auth_secrets".to_string(),
                action: "auth_secrets.token_signing.rotate".to_string(),
                resource_type: "token_signing".to_string(),
                resource_id: previous.clone(),
                result: "success".to_string(),
                request_id,
                details: Some(serde_json::json!({
                    "old_active_kid": previous,
                    "new_active_kid": active_kid,
                    "remove_kids": outcome.removed_kids,
                    "emergency": false,
                })),
            };
            let audit = AuditEventStorage::new(pool);
            if let Err(error) = audit.create_event(&uuid::Uuid::new_v4().to_string(), now_ms, &request).await {
                tracing::warn!(%error, "failed to write token_signing normal rotation audit event");
            }
        }
    }

    async fn apply_token_signing_emergency_rotation(
        &self,
        pool: Arc<sqlx::PgPool>,
        outcome: &TokenSigningRotationOutcome,
    ) {
        let cache = self.app_state.services.core.cache.clone();
        for binding_hash in &outcome.binding_hashes {
            cache.delete(&format!("client:binding:{binding_hash}")).await;
        }
        for key_id in &outcome.installation_key_ids {
            cache.delete(&format!("client:installation:{key_id}")).await;
        }
        for token_hash in &outcome.revocation_hashes {
            cache.delete(&format!("token:revocation_ok:{token_hash}")).await;
        }
        let now_ms = current_timestamp_millis();
        for user_id in &outcome.affected_user_ids {
            cache
                .set_raw(&format!("user:logout_all:{user_id}"), &now_ms.to_string(), EMERGENCY_LOGOUT_MARKER_TTL_SECS)
                .await;
        }

        let revoked_kid = match &outcome.previous_active_kid {
            Some(kid) => kid.clone(),
            None => "unknown".to_string(),
        };
        let new_active_kid = auth_secrets_runtime::token_signing_active_kid();
        let new_kid = new_active_kid.clone().unwrap_or_else(|| "unknown".to_string());
        let cleared_caches =
            outcome.binding_hashes.len() + outcome.installation_key_ids.len() + outcome.revocation_hashes.len();
        let request_id = format!("startup:{}", current_timestamp_millis());
        tracing::warn!(
            target: "security_audit",
            event = "token_signing_emergency_rotation",
            request_id = %request_id,
            user_id = "system:auth_secrets",
            install_id = "none",
            kid = %new_kid,
            revoked_kid = %revoked_kid,
            deleted_bindings = outcome.deleted_bindings,
            revoked_access_tokens = outcome.revoked_access_tokens,
            revoked_refresh_tokens = outcome.revoked_refresh_tokens,
            cleared_caches,
            affected_users = outcome.affected_user_ids.len(),
            "token_signing emergency rotation: revoked sessions and bindings, forced global re-login"
        );

        let request = CreateAuditEventRequest {
            actor_id: "system:auth_secrets".to_string(),
            action: "auth_secrets.token_signing.emergency_rotate".to_string(),
            resource_type: "token_signing".to_string(),
            resource_id: revoked_kid,
            result: "success".to_string(),
            request_id: request_id.clone(),
            details: Some(serde_json::json!({
                "new_active_kid": new_kid,
                "deleted_bindings": outcome.deleted_bindings,
                "revoked_access_tokens": outcome.revoked_access_tokens,
                "revoked_refresh_tokens": outcome.revoked_refresh_tokens,
                "cleared_binding_caches": outcome.binding_hashes.len(),
                "cleared_installation_caches": outcome.installation_key_ids.len(),
                "cleared_revocation_caches": outcome.revocation_hashes.len(),
                "force_logout_all": true,
            })),
        };
        let audit = AuditEventStorage::new(&pool);
        if let Err(error) =
            audit.create_event(&uuid::Uuid::new_v4().to_string(), current_timestamp_millis(), &request).await
        {
            tracing::warn!(%error, "failed to write token_signing emergency rotation audit event");
        }
    }

    /// 周期性清理已失效的 Token 绑定与孤儿安装关联。
    ///
    /// 不再依赖当前 `client_access.mode`：从 `app_only`/`audit` 回滚到 `matrix_open`
    /// 后仍需按 TTL 回收旧绑定，避免残留数据与失效索引持续存在。
    pub(super) fn spawn_client_access_binding_cleanup_task(&self) -> Result<(), Box<dyn std::error::Error>> {
        let pool = self.app_state.services.database_pool();
        let shutdown = self.app_state.services.shutdown_token.clone();
        let client_access = self.app_state.services.core.config.client_access.clone();
        let interval_secs = client_access.binding_cleanup_interval_seconds;
        let legacy_grace_secs = client_access.binding_cleanup_legacy_grace_seconds as i64;
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(Duration::from_secs(interval_secs));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // interval 首次 tick 立即完成；跳过以避免启动瞬间与对账争用连接。
            timer.tick().await;
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {
                        tracing::info!("token binding cleanup task exiting on shutdown");
                        break;
                    }
                    _ = timer.tick() => {
                        let storage = ClientAccessStorage::new((*pool).clone());
                        match storage
                            .cleanup_expired_bindings(current_timestamp_millis(), legacy_grace_secs)
                            .await
                        {
                            Ok(0) => tracing::debug!("token binding cleanup: no expired bindings"),
                            Ok(deleted) => {
                                if let Some(metrics) = global_server_metrics() {
                                    metrics.record_client_access_binding_cleanup(deleted, true);
                                }
                                tracing::info!(deleted, "token binding cleanup: removed expired bindings");
                            }
                            Err(error) => {
                                if let Some(metrics) = global_server_metrics() {
                                    metrics.record_client_access_binding_cleanup(0, false);
                                }
                                tracing::warn!(%error, "token binding cleanup failed");
                            }
                        }
                        refresh_old_kid_binding_gauge(pool.as_ref()).await;
                    }
                }
            }
        });
        Ok(())
    }
}
