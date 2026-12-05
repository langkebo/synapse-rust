//! 黑名单条目的增删查（含分页）与访问统计。
//!
//! 2026-12-05 从 `federation_blacklist.rs` 拆出：主文件已到体积棘轮上限，
//! 且 STO-24（移除需事务 + 影响行数）与 STO-25（游标键）都在这一段。

use super::{
    encode_federation_blacklist_cursor, AddBlacklistRequest, CreateLogRequest, FederationBlacklist,
    FederationBlacklistCursor,
};
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use tracing::info;

impl super::FederationBlacklistStorage {
    /// See [`add_to_blacklist`].
    pub async fn add_to_blacklist(&self, request: AddBlacklistRequest) -> Result<FederationBlacklist, ApiError> {
        let now = current_timestamp_millis();
        let metadata = request.metadata.unwrap_or(serde_json::json!({}));

        let row = sqlx::query_as!(
            FederationBlacklist,
            r#"
            INSERT INTO federation_blacklist (
                server_name, block_type, reason, blocked_by, added_by, added_ts, created_ts, updated_ts, expires_at, is_enabled, metadata
            )
            VALUES ($1, $2, $3, $4, $4, $5, $5, $5, $6, true, $7)
            ON CONFLICT (server_name) DO UPDATE SET
                block_type = $2,
                reason = $3,
                blocked_by = $4,
                updated_ts = $5,
                expires_at = $6,
                is_enabled = true,
                metadata = $7
            RETURNING id, server_name, block_type,
                      reason, COALESCE(blocked_by, 'system') AS "blocked_by!",
                      COALESCE(created_ts, added_ts) AS created_ts,
                      COALESCE(updated_ts, added_ts) AS updated_ts,
                      expires_at, is_enabled, metadata
            "#,
            &request.server_name,
            &request.block_type,
            request.reason.as_deref(),
            &request.blocked_by,
            now,
            request.expires_at,
            &metadata
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to add to blacklist", e))?;

        info!("Added server {} to blacklist", request.server_name);
        Ok(row)
    }

    /// See [`remove_from_blacklist`].
    ///
    /// STO-24: 状态变更与审计日志放在**同一个事务**里，且以影响行数决定是否写审计。
    /// 原先是非原子的两条语句：① 若 server 并不在启用状态，UPDATE 影响 0 行，却仍写
    /// 一条 `active → inactive` 的日志（审计内容失真）；② 日志写入失败时状态已提交。
    pub async fn remove_from_blacklist(&self, server_name: &str, performed_by: &str) -> Result<(), ApiError> {
        let now = current_timestamp_millis();
        let mut tx = self.pool.begin().await.map_err(|e| ApiError::internal_with_cause("Failed to begin tx", e))?;

        let affected = sqlx::query!(
            r#"
            UPDATE federation_blacklist
            SET is_enabled = false, updated_ts = $1
            WHERE server_name = $2 AND is_enabled = true
            "#,
            now,
            server_name
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to remove from blacklist", e))?
        .rows_affected();

        // 0 行 = 本来就没启用：不写一条描述"从启用变为禁用"的失真审计。
        if affected == 0 {
            tx.rollback().await.ok();
            return Ok(());
        }

        self.create_log_in_tx(
            CreateLogRequest {
                server_name: server_name.to_string(),
                action: "remove".to_string(),
                old_status: Some("active".to_string()),
                new_status: Some("inactive".to_string()),
                reason: None,
                performed_by: performed_by.to_string(),
                ip_address: None,
                user_agent: None,
                metadata: None,
            },
            Some(&mut tx),
        )
        .await?;

        tx.commit().await.map_err(|e| ApiError::internal_with_cause("Failed to commit", e))?;
        info!("Removed server {} from blacklist", server_name);
        Ok(())
    }

    /// See [`get_blacklist_entry`].
    pub async fn get_blacklist_entry(&self, server_name: &str) -> Result<Option<FederationBlacklist>, ApiError> {
        let row = sqlx::query_as!(
            FederationBlacklist,
            r#"
            SELECT
                id,
                server_name,
                block_type,
                reason,
                COALESCE(added_by, 'system') AS "blocked_by!",
                COALESCE(created_ts, added_ts) AS created_ts,
                COALESCE(updated_ts, added_ts) AS updated_ts,
                expires_at,
                is_enabled,
                metadata
            FROM federation_blacklist
            WHERE server_name = $1
            "#,
            server_name
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get blacklist entry", e))?;

        Ok(row)
    }

    /// See [`is_server_blocked`].
    pub async fn is_server_blocked(&self, server_name: &str) -> Result<bool, ApiError> {
        let entry = self.get_blacklist_entry(server_name).await?;

        if let Some(entry) = entry {
            if let Some(expires_at) = entry.expires_at {
                let now = current_timestamp_millis();
                if expires_at < now {
                    return Ok(false);
                }
            }
            return Ok(entry.block_type == "blacklist");
        }

        Ok(false)
    }

    /// See [`is_server_whitelisted`].
    pub async fn is_server_whitelisted(&self, server_name: &str) -> Result<bool, ApiError> {
        let row = sqlx::query_as!(
            FederationBlacklist,
            r#"
            SELECT id, server_name, block_type,
                   reason, COALESCE(blocked_by, 'system') AS "blocked_by!",
                   COALESCE(created_ts, added_ts) AS created_ts,
                   COALESCE(updated_ts, added_ts) AS updated_ts,
                   expires_at, is_enabled, metadata
            FROM federation_blacklist
            WHERE server_name = $1 AND block_type = 'whitelist' AND is_enabled = true
            "#,
            server_name
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to check whitelist", e))?;

        Ok(row.is_some())
    }

    /// See [`get_all_blacklist`].
    pub async fn get_all_blacklist(
        &self,
        limit: i32,
        from: Option<FederationBlacklistCursor>,
    ) -> Result<(Vec<FederationBlacklist>, Option<String>), ApiError> {
        let rows = if let Some(cursor) = from {
            sqlx::query_as!(
                FederationBlacklist,
                r#"
                SELECT
                    id,
                    server_name,
                    block_type,
                    reason,
                    COALESCE(added_by, 'system') AS "blocked_by!",
                    COALESCE(created_ts, added_ts) AS created_ts,
                    COALESCE(updated_ts, added_ts) AS updated_ts,
                    expires_at,
                    is_enabled,
                    metadata
                FROM federation_blacklist
                -- STO-25: 游标值与排序键必须是同一个表达式。原先按 `added_ts` 排序、
                -- 却把 `created_ts`（可空，NULL 时被 `unwrap_or(0)` 变成 0）当游标值，
                -- `(added_ts,..) < (0,..)` 恒假 ⇒ 第二页直接为空。统一用
                -- `COALESCE(created_ts, added_ts)`，与 SELECT 里的别名一致。
                WHERE (COALESCE(created_ts, added_ts), server_name) < ($1, $2) AND is_enabled = true
                ORDER BY COALESCE(created_ts, added_ts) DESC, server_name DESC
                LIMIT $3
                "#,
                cursor.created_ts,
                &cursor.server_name,
                limit as i64 + 1
            )
            .fetch_all(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get blacklist", e))?
        } else {
            sqlx::query_as!(
                FederationBlacklist,
                r#"
                SELECT
                    id,
                    server_name,
                    block_type,
                    reason,
                    COALESCE(added_by, 'system') AS "blocked_by!",
                    COALESCE(created_ts, added_ts) AS created_ts,
                    COALESCE(updated_ts, added_ts) AS updated_ts,
                    expires_at,
                    is_enabled,
                    metadata
                FROM federation_blacklist
                WHERE is_enabled = true
                ORDER BY COALESCE(created_ts, added_ts) DESC, server_name DESC
                LIMIT $1
                "#,
                limit as i64 + 1
            )
            .fetch_all(&*self.pool)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to get blacklist", e))?
        };

        let next_batch = if rows.len() > limit as usize {
            rows.get(limit as usize - 1).map(|last| {
                // STO-25: `created_ts` 已由 SQL 兜底为 `COALESCE(created_ts, added_ts)`，
                // 这里再兜一次 0 只为类型安全；正常路径不会是 NULL。
                encode_federation_blacklist_cursor(&FederationBlacklistCursor {
                    created_ts: last.created_ts.unwrap_or(0),
                    server_name: last.server_name.clone(),
                })
            })
        } else {
            None
        };

        Ok((rows.into_iter().take(limit as usize).collect(), next_batch))
    }
}
