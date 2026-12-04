//! Per-reader pending/processed rows, cancellation, and burn scheduling.

use super::*;

impl BurnAfterReadService {
    /// See [`get_pending_burns`].
    ///
    /// Returns unprocessed rows *plus* rows processed within
    /// [`BurnRolloutConfig::pending_retention_ms`]. Without the latter, a client
    /// that was offline while the sweep ran would never learn that its copy
    /// burned. 保留期默认 7 天，可由 `experimental.burn_pending_retention_ms`
    /// 覆盖（B26）。
    ///
    /// B29：读路径**不做**焚毁准入。房间失格后 sweep 会把任务置 `cancelled` 并把
    /// pending 行标成 processed；如果这里继续 403，客户端就再也看不到这些行，
    /// 本地副本会一直留到 delete_ts 之后（服务端已取消、不会再删）。准入仍由
    /// 写路径（enable/track/mark/cancel）与路由层的房间成员校验保证。
    ///
    /// B30：每条行附带登记表终态。`state = "cancelled"` 告诉客户端这条消息不会
    /// 再被撤回，应立即清理本地副本；否则客户端只能从 `is_processed` 推断「已焚
    /// 毁」，与「已取消」不可区分，最终按 `delete_ts` 到期删除，两端终态分叉。
    pub async fn get_pending_burns(&self, user_id: &str, room_id: &str) -> ApiResult<Vec<BurnEvent>> {
        let mut rows = self
            .storage
            .get_pending_burns(user_id, room_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to get pending burns", e))?;

        let processed_cutoff = current_timestamp_millis() - self.rollout_config.pending_retention_ms;
        let processed = self
            .storage
            .get_processed_burns(user_id, room_id, processed_cutoff)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to get processed burns", e))?;
        rows.extend(processed);

        rows.sort_by_key(|r| (r.delete_ts, r.id));
        rows.dedup_by_key(|r| r.id);

        // 批量取登记状态（`= ANY($1)`，避免逐行 N+1）；缺失登记行的老明文数据
        // 保持 `None`，客户端按「非 cancelled」处理。
        let event_ids: Vec<String> = rows.iter().map(|r| r.event_id.clone()).collect();
        let states: std::collections::HashMap<String, String> = self
            .storage
            .get_burn_events_batch(&event_ids)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to read burn event states", e))?
            .into_iter()
            .map(|r| (r.event_id, r.state))
            .collect();

        Ok(rows
            .into_iter()
            .map(|r| BurnEvent {
                state: states.get(&r.event_id).cloned(),
                id: r.id,
                event_id: r.event_id,
                room_id: r.room_id,
                user_id: r.user_id,
                created_ts: r.created_ts,
                delete_ts: r.delete_ts,
                is_processed: r.is_processed,
                is_dead_letter: r.is_dead_letter,
            })
            .collect())
    }

    /// See [`cancel_burn`].
    pub async fn cancel_burn(&self, user_id: &str, room_id: &str, event_id: &str) -> ApiResult<()> {
        // 准入单一真源：取消与登记、标记共用同一判定，不在 handler 层重复。
        self.ensure_burn_eligible(room_id, user_id).await?;

        // B35：更新 0 行（消息不存在 / 已取消 / 已处理）不能再返回成功，
        // 否则客户端会以为取消失效的消息已经作废。
        let cancelled = self
            .storage
            .cancel_burn(user_id, room_id, event_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to cancel burn", e))?;
        if !cancelled {
            return Err(synapse_common::ApiError::not_found("Burn entry not found or already processed"));
        }

        Ok(())
    }

    /// See [`delete_burned_message`].
    ///
    /// Records that `user_id`'s copy of `event_id` has burned. 服务端是否撤回
    /// 事件由到期 sweep 决定（v2：以作者身份 redaction），本方法只落审计日志，
    /// 不直接触碰事件图。
    pub async fn delete_burned_message(&self, user_id: &str, room_id: &str, event_id: &str) -> ApiResult<()> {
        // B0-3：记录焚毁同样受准入约束，避免绕过 enable 的 403 直接写 pending 行。
        self.ensure_burn_eligible(room_id, user_id).await?;

        let now = current_timestamp_millis();

        self.storage
            .log_burned_event(user_id, room_id, event_id, now)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to log burned event", e))?;

        Ok(())
    }

    /// See [`schedule_burn`].
    ///
    /// Returns the effective deletion deadline. Re-scheduling the same event
    /// never pushes an existing deadline back: the storage layer keeps the
    /// earlier of the two, so a client re-reading a message cannot extend its
    /// lifetime indefinitely.
    pub async fn schedule_burn(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        burn_after_ms: i64,
    ) -> ApiResult<i64> {
        // B2：mark/read 入口同样受 1:1 私密好友准入约束，房间在启用后
        // 变为不合格（例如第三人加入）时也必须 403。
        self.ensure_burn_eligible(room_id, user_id).await?;

        let now = current_timestamp_millis();
        let delete_at = now + burn_after_ms;

        let row = self
            .storage
            .schedule_burn(user_id, room_id, event_id, delete_at)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to schedule burn", e))?;

        Ok(row.delete_ts)
    }

    /// 读取消息级阅后即焚登记。
    ///
    /// 加密消息的 `content` 对服务端不可见，`ttl_ms` 只能来自发送方 `track`
    /// 时写入的注册表行。回执调度与 `mark_burn_read` 都以这里为准。
    pub async fn get_burn_event(
        &self,
        event_id: &str,
    ) -> ApiResult<Option<synapse_storage::burn_after_read::BurnEventRegistryRow>> {
        self.storage
            .get_burn_event(event_id)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to read burn event registry", e))
    }

    /// 明文兜底登记：正文里带 `m.burn_after_read` 的消息没有走过 `track`，
    /// 由回执路径把正文 TTL 补写进注册表，供后续读者复用同一条消息级 TTL。
    ///
    /// 存储层按 `event_id` 幂等：并发补登记时保留首次写入的 TTL。
    pub async fn register_burn_event(&self, event_id: &str, room_id: &str, sender: &str, ttl_ms: i64) -> ApiResult<()> {
        validate_burn_after_ms(ttl_ms)?;

        self.storage
            .register_burn_event(event_id, room_id, sender, ttl_ms)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to register burn event", e))?;

        Ok(())
    }

    /// 回执驱动的焚毁调度：本地 `/receipt`、`/read_markers` 与联邦回执共用。
    ///
    /// 边界（与 [`schedule_burn`](Self::schedule_burn) 一致，避免两套语义）：
    /// - 只在 `m.read` / `m.read.private` 回执上触发；`m.fully_read` 等标记不算
    ///   「读到某条具体消息」。
    /// - TTL 以**消息级注册表**为准（加密消息服务端看不到正文，只能信 `track`
    ///   登记的 `ttl_ms`）；只有注册表缺行（未走 `track` 的明文消息）时才回退
    ///   到正文 `m.burn_after_read.ttl_ms`，并把该 TTL 补登记进注册表。
    /// - 发送方自己不发：允许的话就能替别人驱动焚毁状态。
    /// - 任何失败都只记日志，**不能**影响回执本身。
    ///
    /// B13：此前只有本地回执会走到这里，联邦用户的 `m.receipt` EDU 完全不调度
    /// 焚毁，导致 federated 房间里「对方已读」永远不触发倒计时。把逻辑收敛到
    /// 服务层后，两条入口共用同一份判定。
    ///
    /// 返回值表示是否真的写入了焚毁倒计时（用于联邦回执侧的指标统计）；
    /// 所有“不归本端触发”的分支都返回 false，且不得产生任何副作用。
    pub async fn schedule_burn_on_read(
        &self,
        user_id: &str,
        room_id: &str,
        event_id: &str,
        receipt_type: &str,
    ) -> bool {
        if !matches!(receipt_type, "m.read" | "m.read.private") {
            return false;
        }

        let burn_after_ms = match self.get_burn_event(event_id).await {
            Ok(Some(record)) => {
                // 跨房间（不该发生）、自己发的消息、已焚毁、或因失格被取消：
                // 都不该由本端触发；尤其 cancelled 行不能被后续回执复活。
                if record.room_id != room_id
                    || record.sender == user_id
                    || matches!(record.state.as_str(), "redacted" | "cancelled")
                {
                    return false;
                }
                record.ttl_ms
            }
            Ok(None) => {
                // 明文兜底：消息没有注册表行，从正文读取 TTL 并补登记。
                let Some(reader) = self.event_reader.as_ref() else {
                    return false;
                };
                let event = match reader.get_event(room_id, event_id).await {
                    Ok(Some(event)) => event,
                    Ok(None) => return false,
                    Err(e) => {
                        ::tracing::warn!(error = %e, room_id, event_id, "failed to read event for burn backfill");
                        return false;
                    }
                };
                let Some(sender) = event.get("sender").and_then(|v| v.as_str()) else {
                    return false;
                };
                if sender == user_id {
                    return false;
                }
                let Some(ttl_ms) = event
                    .get("content")
                    .and_then(|c| c.get("m.burn_after_read"))
                    .and_then(|v| v.get("ttl_ms"))
                    .and_then(serde_json::Value::as_i64)
                else {
                    return false;
                };

                // 未开启阅后即焚的房间不建行，避免污染 pending 列表。
                match self.get_burn_settings(room_id).await {
                    Ok(Some(settings)) if settings.is_enabled => {}
                    Ok(_) => return false,
                    Err(e) => {
                        ::tracing::warn!(error = %e, room_id, event_id, "failed to read burn settings");
                        return false;
                    }
                }

                if let Err(e) = self.register_burn_event(event_id, room_id, sender, ttl_ms).await {
                    ::tracing::warn!(
                        error = %e,
                        room_id,
                        event_id,
                        "failed to backfill burn registry from plaintext content"
                    );
                    return false;
                }
                ttl_ms
            }
            Err(e) => {
                ::tracing::warn!(error = %e, room_id, event_id, "failed to read burn registry");
                return false;
            }
        };

        // 调度失败不能只打一行日志——sweep 只处理已存在的 pending 行，
        // 不会反查「已读未登记」的消息。这里对瞬时 DB 错误做有限次重试，
        // 覆盖抖动；仍失败则升级为 error + 指标，提示需要人工补偿。
        // 重试之间只让出调度权（不睡固定窗口）：回执是请求内路径。
        let max_attempts = self.rollout_config.schedule_max_attempts.max(1);
        for attempt in 0..max_attempts {
            match self.schedule_burn(user_id, room_id, event_id, burn_after_ms).await {
                Ok(_) => return true,
                Err(e) if attempt + 1 < max_attempts => {
                    ::tracing::warn!(
                        error = %e,
                        attempt,
                        room_id,
                        event_id,
                        "read receipt landed but burn scheduling failed; retrying"
                    );
                    tokio::task::yield_now().await;
                }
                Err(e) => {
                    // B28：重试耗尽必须落指标，仅靠日志无法告警量化。
                    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                        metrics.burn.record_schedule_failure();
                    }
                    ::tracing::error!(
                        error = %e,
                        room_id,
                        event_id,
                        "burn scheduling failed after retries; this message will not count down until another receipt or manual compensation"
                    );
                }
            }
        }
        false
    }
}
