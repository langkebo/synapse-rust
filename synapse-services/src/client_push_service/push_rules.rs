//! Push rule 的 CRUD、启用开关与全量文档读取。

use serde_json::Value;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiError;
use synapse_storage::push::PushRuleWriteError;

use super::rules::{ensure_push_rule_within_limits, rule_to_json, rules_to_content};
use super::{ClientPushService, UpsertPushRuleRequest, MAX_PUSH_RULES_PER_USER};

impl ClientPushService {
    /// See [`get_push_rules_content`].
    ///
    /// The `push_rules` table is the single authority for a user's rules: both the
    /// per-rule CRUD endpoints and this full-document reader operate on it. An empty
    /// table yields `None` so callers fall back to the spec defaults.
    pub async fn get_push_rules_content(&self, user_id: &str) -> Result<Option<Value>, ApiError> {
        let rows = self
            .push_storage
            .get_all_push_rules(user_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get push rules", e))?;
        if rows.is_empty() {
            return Ok(None);
        }
        Ok(Some(rules_to_content(rows)))
    }

    /// See [`get_user_push_rules`].
    pub async fn get_user_push_rules(&self, user_id: &str, scope: &str, kind: &str) -> Result<Vec<Value>, ApiError> {
        let rules = self
            .push_storage
            .get_user_push_rules(user_id, scope, kind)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))?;

        Ok(rules
            .into_iter()
            .map(|row| {
                rule_to_json(
                    &row.rule_id,
                    row.is_default,
                    row.is_enabled,
                    row.pattern.as_deref(),
                    row.conditions.as_ref(),
                    row.actions,
                )
            })
            .collect())
    }

    /// See [`upsert_push_rule`].
    ///
    /// `before` / `after` position the rule within its `(scope, kind)` group (B-34).
    /// Giving both is contradictory and an unknown anchor is client input we cannot
    /// honour, so both surface as `400 M_INVALID_PARAM` rather than a silent pick or
    /// a 500.
    pub async fn upsert_push_rule(&self, request: UpsertPushRuleRequest) -> Result<i64, ApiError> {
        // ELEMENTSEC-2026-1071: bound rule count and per-rule size before touching
        // storage, so an abusive client cannot exhaust disk/memory. The cheap
        // in-memory checks run first; the per-user count (one indexed `COUNT(*)`)
        // runs last so it is only paid when the request is otherwise well-formed.
        ensure_push_rule_within_limits(&request.rule_id, request.conditions.as_ref(), &request.actions)?;
        if request.before.is_some() && request.after.is_some() {
            return Err(ApiError::invalid_param("Cannot specify both `before` and `after`"));
        }
        let existing = self
            .push_storage
            .count_push_rules_excluding(&request.user_id, &request.scope, &request.kind, &request.rule_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to count push rules", e))?;
        if existing >= MAX_PUSH_RULES_PER_USER {
            return Err(ApiError::too_large(format!(
                "Push rule count {existing} exceeds the limit of {MAX_PUSH_RULES_PER_USER}"
            )));
        }
        let now = current_timestamp_millis();
        self.push_storage
            .upsert_push_rule(
                &request.user_id,
                &request.scope,
                &request.kind,
                &request.rule_id,
                &request.pattern,
                &request.conditions,
                &request.actions,
                request.before.as_deref(),
                request.after.as_deref(),
                now,
            )
            .await
            .map_err(|e| match e {
                PushRuleWriteError::ConflictingPosition => {
                    ApiError::invalid_param("Cannot specify both `before` and `after`")
                }
                PushRuleWriteError::AnchorNotFound { anchor } => {
                    ApiError::invalid_param(format!("Unknown push rule `{anchor}` in this kind"))
                }
                PushRuleWriteError::Sqlx(e) => ApiError::internal_with_cause("Failed to save push rule", e),
            })?;
        // OBS-01 (P1): Push rule 控制通知过滤策略（房间/关键词/事件类型），是
        // 用户可控制的通知行为边界。记录操作类型和规则 ID；不记录 pattern/conditions
        // 内容（可能含关键词等用户数据）。
        ::tracing::info!(
            target: "security_audit",
            event = "push_rule_upserted",
            user_id = %request.user_id,
            scope = %request.scope,
            kind = %request.kind,
            rule_id = %request.rule_id,
            "Push rule upserted"
        );
        Ok(now)
    }

    /// See [`delete_push_rule`].
    pub async fn delete_push_rule(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
        rule_id: &str,
    ) -> Result<bool, ApiError> {
        let rows = self
            .push_storage
            .delete_push_rule(user_id, scope, kind, rule_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to delete push rule", e))?;
        // OBS-01 (P1): 删除 push rule 留痕。
        if rows > 0 {
            ::tracing::info!(
                target: "security_audit",
                event = "push_rule_deleted",
                user_id = %user_id,
                scope = %scope,
                kind = %kind,
                rule_id = %rule_id,
                "Push rule deleted"
            );
        }
        Ok(rows > 0)
    }

    /// See [`set_push_rule_actions`].
    pub async fn set_push_rule_actions(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
        rule_id: &str,
        actions: &Value,
    ) -> Result<(), ApiError> {
        // ELEMENTSEC-2026-1071: replacing a rule's actions changes its total size,
        // so re-check the cap against the stored conditions. A missing rule is a
        // silent no-op (unchanged behaviour), hence the check is skipped for it.
        let rules = self
            .push_storage
            .get_user_push_rules(user_id, scope, kind)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get push rules", e))?;
        if let Some(row) = rules.iter().find(|row| row.rule_id == rule_id) {
            ensure_push_rule_within_limits(rule_id, row.conditions.as_ref(), actions)?;
        }
        self.push_storage
            .update_push_rule_actions(user_id, scope, kind, rule_id, actions)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update push rule actions", e))?;
        // OBS-01 (P1): Push rule actions 控制通知行为（notify / don't_notify / coalesce）。
        ::tracing::info!(
            target: "security_audit",
            event = "push_rule_actions_updated",
            user_id = %user_id,
            scope = %scope,
            kind = %kind,
            rule_id = %rule_id,
            "Push rule actions updated"
        );
        Ok(())
    }

    /// See [`get_push_rule_enabled`].
    pub async fn get_push_rule_enabled(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
        rule_id: &str,
    ) -> Result<Option<bool>, ApiError> {
        self.push_storage
            .get_push_rule_enabled(user_id, scope, kind, rule_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Database error", e))
    }

    /// See [`set_push_rule_enabled`].
    pub async fn set_push_rule_enabled(
        &self,
        user_id: &str,
        scope: &str,
        kind: &str,
        rule_id: &str,
        enabled: bool,
    ) -> Result<(), ApiError> {
        self.push_storage
            .set_push_rule_enabled(user_id, scope, kind, rule_id, enabled)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to update push rule enabled", e))?;
        // OBS-01 (P1): 启用/禁用 push rule 是通知行为开关，留痕。
        ::tracing::info!(
            target: "security_audit",
            event = if enabled { "push_rule_enabled" } else { "push_rule_disabled" },
            user_id = %user_id,
            scope = %scope,
            kind = %kind,
            rule_id = %rule_id,
            enabled = enabled,
            "Push rule enabled/disabled toggled"
        );
        Ok(())
    }
}
