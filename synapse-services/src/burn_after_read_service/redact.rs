//! 到期 redaction 执行器：把已到期的焚毁登记落成真正的 `m.room.redaction`。
//!
//! 两段式设计：
//! 1. [`super::sweep::process_expired_burns`] 只负责审计 + 标记 pending 行已处理，
//!    并把到期事件入队到 `burn_redaction_jobs`（入队不受 redaction 开关影响，见 B8）；
//! 2. 本模块的 [`process_burn_redactions`] 认领到期 job，以**原作者身份**撤回事件。
//!
//! 只有「1:1 私密 + 互为好友 + 已加密」的房间才能开启焚毁，因此这里的 redaction
//! 不会造成「一个读者删掉全房间消息」的越权：房间里本来就只有作者与读者两人。

use super::*;

/// 单次最多认领的 redaction job 数。一次 sweep 里批量处理，避免长时间占用连接。
const BURN_REDACTION_BATCH: i64 = 20;

/// `redacting` 状态超过该时长视为 worker 崩溃遗留，回收为 `queued`（B7）。
const BURN_REDACTING_STALE_MS: i64 = 10 * 60 * 1000;

/// 记录一次 redaction 处理结果；指标未安装（启动早期 / 测试）时静默跳过。
fn record_redaction_metric(result: &str) {
    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
        metrics.burn.record_redaction(result);
    }
}

impl BurnAfterReadService {
    /// 认领并执行到期的 redaction job，返回成功撤回的 `event_id` 列表。
    ///
    /// * redaction 总开关关闭时直接返回空（生产默认关闭）。
    /// * `dry_run` 只看不删：记录将要撤回的事件并把 job 标记完成，但不动事件图。
    /// * 失败走 `fail_redaction_job`，由存储层按重试预算决定是否转 `failed`。
    pub async fn process_burn_redactions(&self) -> ApiResult<Vec<String>> {
        if !self.rollout_config.enabled {
            return Ok(Vec::new());
        }

        let Some(redactor) = self.redactor.as_ref() else {
            ::tracing::warn!("阅后即焚 redaction 已开启但未注入 redactor，跳过本轮");
            return Ok(Vec::new());
        };

        // B7：先把崩溃遗留的 `redacting` job 放回队列，再做认领；否则它们会
        // 永远停在进行中，既不会被重试也不会被清理。
        let now = current_timestamp_millis();
        if let Err(e) = self.storage.reclaim_stale_redaction_jobs(now - BURN_REDACTING_STALE_MS).await {
            ::tracing::warn!(error = %e, "回收卡在 redacting 的焚毁 redaction job 失败，下一轮重试");
        }

        let jobs = self
            .storage
            .claim_due_redaction_jobs(now, BURN_REDACTION_BATCH)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to claim redaction jobs", e))?;

        if jobs.is_empty() {
            return Ok(Vec::new());
        }

        let mut redacted = Vec::with_capacity(jobs.len());
        for job in jobs {
            if self.rollout_config.dry_run {
                // 观察模式：不修改 `burn_events.state`，否则登记表会谎报「已撤回」。
                ::tracing::info!(
                    event_id = %job.event_id,
                    room_id = %job.room_id,
                    sender = %job.sender,
                    "[burn] redaction dry-run: would redact as author"
                );
                if let Err(e) = self.storage.finish_redaction_job(job.id).await {
                    ::tracing::error!(error = %e, job_id = job.id, "Failed to finish dry-run redaction job");
                }
                record_redaction_metric("dry_run");
                continue;
            }

            match redactor.redact_as_author(&job.room_id, &job.event_id, &job.sender).await {
                Ok(()) => {
                    // 状态推进失败时**不能**把 job 标完成（P1-4）：`burn_events`
                    // 仍是 `sent`，媒体宽限期清理就永远不会认领它。这里把 job
                    // 交回重试队列，由重试预算决定后续是否转 `failed`。
                    if let Err(e) = self.storage.set_burn_event_state(&job.event_id, "redacted").await {
                        ::tracing::error!(
                            error = %e,
                            event_id = %job.event_id,
                            job_id = job.id,
                            "Redacted the event but failed to mark the registry state; job will be retried"
                        );
                        record_redaction_metric("state_write_failure");
                        if let Err(store_err) = self.storage.fail_redaction_job(job.id, &e.to_string()).await {
                            ::tracing::error!(
                                error = %store_err,
                                job_id = job.id,
                                "Failed to record redaction state-write failure"
                            );
                        }
                        continue;
                    }
                    if let Err(e) = self.storage.finish_redaction_job(job.id).await {
                        ::tracing::error!(error = %e, job_id = job.id, "Failed to finish redaction job");
                    }
                    ::tracing::info!(
                        event_id = %job.event_id,
                        room_id = %job.room_id,
                        sender = %job.sender,
                        "burn-after-read event redacted as its author"
                    );
                    record_redaction_metric("success");
                    redacted.push(job.event_id);
                }
                Err(e) => {
                    ::tracing::error!(
                        error = %e,
                        event_id = %job.event_id,
                        room_id = %job.room_id,
                        "Failed to redact burn event"
                    );
                    record_redaction_metric("failure");
                    if let Err(store_err) = self.storage.fail_redaction_job(job.id, &e.to_string()).await {
                        ::tracing::error!(
                            error = %store_err,
                            job_id = job.id,
                            "Failed to record redaction job failure"
                        );
                    }
                }
            }
        }

        Ok(redacted)
    }

    /// 管理端手动重放（P1-4）：把已越过自动重试预算的 `failed` 撤回任务
    /// 重新排队，返回本次重放条数。
    ///
    /// 不受 rollout 开关拦截：管理员确认后应能先重排，真正执行仍由
    /// [`process_burn_redactions`] 的开关与 redactor 决定。
    pub async fn replay_failed_redaction_jobs(&self, limit: i64) -> ApiResult<u64> {
        let replayed = self
            .storage
            .requeue_failed_redaction_jobs(synapse_common::current_timestamp_millis(), limit)
            .await
            .map_err(|e| ApiError::internal(format!("Failed to replay failed redaction jobs: {e}")))?;
        if replayed > 0 {
            ::tracing::info!(count = replayed, "管理员重放了失败的阅后即焚撤回任务");
        }
        Ok(replayed)
    }
}
