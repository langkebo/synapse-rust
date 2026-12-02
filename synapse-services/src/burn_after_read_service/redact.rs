//! 到期 redaction 执行器：把已到期的焚毁登记落成真正的 `m.room.redaction`。
//!
//! 两段式设计：
//! 1. [`super::sweep::process_expired_burns`] 只负责审计 + 标记 pending 行已处理，
//!    并在 redaction 开启时把事件入队到 `burn_redaction_jobs`；
//! 2. 本模块的 [`process_burn_redactions`] 认领到期 job，以**原作者身份**撤回事件。
//!
//! 只有「1:1 私密 + 互为好友 + 已加密」的房间才能开启焚毁，因此这里的 redaction
//! 不会造成「一个读者删掉全房间消息」的越权：房间里本来就只有作者与读者两人。

use super::*;

/// 单次最多认领的 redaction job 数。一次 sweep 里批量处理，避免长时间占用连接。
const BURN_REDACTION_BATCH: i64 = 20;

impl BurnAfterReadService {
    /// 认领并执行到期的 redaction job，返回成功撤回的 `event_id` 列表。
    ///
    /// * redaction 总开关关闭时直接返回空（生产默认关闭）。
    /// * `dry_run` 只看不删：记录将要撤回的事件并把 job 标记完成，但不动事件图。
    /// * 失败走 `fail_redaction_job`，由存储层按重试预算决定是否转 `failed`。
    pub async fn process_burn_redactions(&self) -> ApiResult<Vec<String>> {
        if !self.redaction_config.enabled {
            return Ok(Vec::new());
        }

        let Some(redactor) = self.redactor.as_ref() else {
            ::tracing::warn!("阅后即焚 redaction 已开启但未注入 redactor，跳过本轮");
            return Ok(Vec::new());
        };

        let jobs = self
            .storage
            .claim_due_redaction_jobs(current_timestamp_millis(), BURN_REDACTION_BATCH)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to claim redaction jobs", e))?;

        if jobs.is_empty() {
            return Ok(Vec::new());
        }

        let mut redacted = Vec::with_capacity(jobs.len());
        for job in jobs {
            if self.redaction_config.dry_run {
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
                continue;
            }

            match redactor.redact_as_author(&job.room_id, &job.event_id, &job.sender).await {
                Ok(()) => {
                    if let Err(e) = self.storage.set_burn_event_state(&job.event_id, "redacted").await {
                        ::tracing::error!(
                            error = %e,
                            event_id = %job.event_id,
                            "Redacted the event but failed to mark the registry state"
                        );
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
                    redacted.push(job.event_id);
                }
                Err(e) => {
                    ::tracing::error!(
                        error = %e,
                        event_id = %job.event_id,
                        room_id = %job.room_id,
                        "Failed to redact burn event"
                    );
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
}
