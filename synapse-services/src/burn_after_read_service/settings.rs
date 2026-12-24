//! Room switch and per-user default configuration.

use super::*;

impl BurnAfterReadService {
    /// See [`set_burn_enabled`].
    pub async fn set_burn_enabled(
        &self,
        user_id: &str,
        room_id: &str,
        enabled: bool,
        burn_after_ms: i64,
    ) -> ApiResult<()> {
        validate_burn_after_ms(burn_after_ms)?;

        // B0-3：只有 1:1 私密好友且已加密的房间才能开启。
        // 关闭永远放行，否则房间一旦不再满足条件（解除好友/取消私密）就永远关不掉。
        if enabled {
            self.ensure_burn_eligible(room_id, user_id).await?;
        }

        self.storage
            .set_settings(user_id, room_id, enabled, burn_after_ms)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to set burn settings", e))?;

        if let Some(publisher) = self.state_publisher.as_ref() {
            publisher.publish_burn_state(room_id, user_id, enabled, burn_after_ms).await?;
        }

        Ok(())
    }

    /// See [`get_burn_settings`].
    ///
    /// D17: the effective switch is **room-level**. Any member's latest write
    /// applies to the whole room, so a reader who never touched the toggle
    /// (e.g. B in a room configured by A) still sees it as enabled and may
    /// mark events. Per-user rows are kept only as write history.
    pub async fn get_burn_settings(&self, room_id: &str) -> ApiResult<Option<BurnSettings>> {
        let row = self
            .storage
            .get_room_settings(room_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to get burn settings", e))?;

        Ok(row.map(|r| BurnSettings {
            is_enabled: r.is_enabled,
            burn_after_ms: sanitize_stored_burn_after_ms(r.burn_after_ms),
        }))
    }

    /// 读取**对调用者可见的**房间开关。
    ///
    /// 准入判定收敛在服务层：不满足「1:1 私密好友 + 已加密」时按「未启用」返回
    /// `None`，避免 handler 各自调用 `ensure_burn_eligible` 再决定是否掩码。
    ///
    /// 只有「无权限」才掩码为 `None`；数据库等内部错误必须原样上抛（P2-12），
    /// 否则一次 DB 故障会被客户端误读成「该房间未开启焚毁」。
    pub async fn get_effective_burn_settings(&self, room_id: &str, user_id: &str) -> ApiResult<Option<BurnSettings>> {
        match self.ensure_burn_eligible(room_id, user_id).await {
            Ok(()) => self.get_burn_settings(room_id).await,
            Err(e) if e.is_forbidden() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// See [`set_user_default`].
    pub async fn set_user_default(&self, user_id: &str, default_burn_ms: i64) -> ApiResult<()> {
        validate_burn_after_ms(default_burn_ms)?;

        self.storage
            .set_user_default(user_id, default_burn_ms)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to set user default", e))?;

        Ok(())
    }

    /// See [`get_user_default`].
    pub async fn get_user_default(&self, user_id: &str) -> ApiResult<Option<i64>> {
        let row = self
            .storage
            .get_user_default(user_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to get user default", e))?;

        Ok(row.map(|r| r.default_burn_ms))
    }

    /// Resolve the effective delay for a room-level `burn_after_ms` setting.
    ///
    /// Precedence: the value supplied with the request, then the reader's
    /// stored default (`PUT /_matrix/vendor/v1/user/burn/config`), then
    /// [`DEFAULT_BURN_AFTER_MS`]. Without this lookup the stored default is a
    /// write-only setting and every room silently falls back to one minute.
    pub async fn resolve_burn_after_ms(&self, user_id: &str, explicit: Option<i64>) -> ApiResult<i64> {
        if let Some(ms) = explicit {
            validate_burn_after_ms(ms)?;
            return Ok(ms);
        }

        // A stored default may predate validation; never let a legacy bad value
        // reject every later enable request.
        Ok(self.get_user_default(user_id).await?.map_or(DEFAULT_BURN_AFTER_MS, sanitize_stored_burn_after_ms))
    }

    /// See [`get_user_stats`].
    pub async fn get_user_stats(&self, user_id: &str) -> ApiResult<BurnStats> {
        let row = self
            .storage
            .get_user_stats(user_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to get user stats", e))?;

        Ok(BurnStats {
            total_burned: row.total_burned,
            total_pending: row.total_pending,
            rooms_enabled: row.rooms_enabled,
        })
    }
}
