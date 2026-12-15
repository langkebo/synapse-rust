//! 黑名单条目的增删查（含分页）与访问统计。
//!
//! 2026-12-05 从 `federation_blacklist.rs` 拆出：主文件已到体积棘轮上限，
//! 且 STO-24（移除需事务 + 影响行数）与 STO-25（游标键）都在这一段。

use super::{
    encode_federation_blacklist_cursor, AddBlacklistRequest, CreateLogRequest, FederationBlacklist,
    FederationBlacklistCursor, UpdateStatsRequest,
};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use synapse_common::current_timestamp_millis;
use synapse_common::error::ApiError;
use tracing::info;

/// `federation_access_stats` 的一行：某个远端服务器的累计访问统计。
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct FederationAccessStats {
    /// 主键。
    pub id: i64,
    /// 被统计的服务器名。
    pub server_name: String,
    /// 累计请求数（含未计时请求）。
    pub total_requests: i64,
    /// 累计成功请求数。
    pub successful_requests: i64,
    /// 累计失败请求数。
    pub failed_requests: i64,
    /// 最近一次请求时间（毫秒）。
    pub last_request_ts: Option<i64>,
    /// 最近一次成功时间（毫秒）。
    pub last_success_ts: Option<i64>,
    /// 最近一次失败时间（毫秒）。
    pub last_failure_ts: Option<i64>,
    /// 已计时请求的加权平均耗时（毫秒）。
    pub average_response_time_ms: f64,
    /// 失败率（`failed_requests / total_requests`）。
    pub error_rate: f64,
    /// 累计耗时（毫秒），仅累加提供了 `response_time_ms` 的请求。
    pub total_response_time_ms: f64,
    /// 参与均值的计时请求数。
    pub timed_requests: i64,
    /// 行创建时间（毫秒）。
    pub created_ts: i64,
    /// 行更新时间（毫秒）。
    pub updated_ts: i64,
}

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
            if let Err(e) = tx.rollback().await {
                ::tracing::warn!(server_name = %server_name, error = %e, "Failed to roll back no-op blacklist removal");
            }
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

    /// 记录一次联邦请求的访问统计。
    ///
    /// STO-26：均值是计时样本的加权平均（累计耗时 / 计时请求数），`response_time_ms`
    /// 为 `None` 时只累加计数、不参与均值，避免未计时请求稀释耗时。
    pub async fn update_access_stats(&self, request: UpdateStatsRequest) -> Result<FederationAccessStats, ApiError> {
        let now = current_timestamp_millis();

        let row = sqlx::query_as!(
            FederationAccessStats,
            r#"
            INSERT INTO federation_access_stats (server_name, total_requests, successful_requests, failed_requests,
                last_request_ts, last_success_ts, last_failure_ts, average_response_time_ms, error_rate,
                total_response_time_ms, timed_requests, created_ts, updated_ts)
            VALUES ($1, 1, $2, $3, $4, $5, $6, COALESCE($7, 0::float8), $8,
                COALESCE($7, 0::float8), CASE WHEN $7 IS NULL THEN 0 ELSE 1 END, $4, $4)
            ON CONFLICT (server_name) DO UPDATE SET
                total_requests = federation_access_stats.total_requests + 1,
                successful_requests = federation_access_stats.successful_requests + $2,
                failed_requests = federation_access_stats.failed_requests + $3,
                last_request_ts = $4,
                last_success_ts = COALESCE($5, federation_access_stats.last_success_ts),
                last_failure_ts = COALESCE($6, federation_access_stats.last_failure_ts),
                average_response_time_ms = CASE
                    WHEN $7 IS NOT NULL THEN
                        (federation_access_stats.total_response_time_ms + $7)
                        / (federation_access_stats.timed_requests + 1)::float8
                    ELSE federation_access_stats.average_response_time_ms
                END,
                total_response_time_ms = federation_access_stats.total_response_time_ms + COALESCE($7, 0::float8),
                timed_requests = federation_access_stats.timed_requests
                    + CASE WHEN $7 IS NULL THEN 0 ELSE 1 END,
                error_rate = CAST(federation_access_stats.failed_requests + $3 AS FLOAT) / NULLIF(federation_access_stats.total_requests + 1, 0),
                updated_ts = $4
            RETURNING id, server_name, total_requests, successful_requests, failed_requests, last_request_ts, last_success_ts, last_failure_ts, average_response_time_ms, error_rate, total_response_time_ms, timed_requests, created_ts, updated_ts
            "#,
            &request.server_name,
            if request.is_success { 1_i64 } else { 0_i64 },
            if request.is_success { 0_i64 } else { 1_i64 },
            now,
            if request.is_success { Some(now) } else { None::<i64> },
            if request.is_success { None::<i64> } else { Some(now) },
            request.response_time_ms,
            if request.is_success { 0.0_f64 } else { 1.0_f64 }
        )
        .fetch_one(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to update access stats", e))?;

        Ok(row)
    }

    /// 读取某服务器最近一次写入的访问统计；无记录返回 `None`。
    pub async fn get_access_stats(&self, server_name: &str) -> Result<Option<FederationAccessStats>, ApiError> {
        let row = sqlx::query_as!(
            FederationAccessStats,
            r#"
            SELECT id, server_name, total_requests, successful_requests, failed_requests,
                last_request_ts, last_success_ts, last_failure_ts, average_response_time_ms, error_rate,
                total_response_time_ms, timed_requests, created_ts, updated_ts
            FROM federation_access_stats WHERE server_name = $1
            "#,
            server_name
        )
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| ApiError::internal_with_cause("Failed to get access stats", e))?;

        Ok(row)
    }
}
