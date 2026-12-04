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
    /// * `dry_run` 只看不删：记录将要撤回的事件并把 job 落为 `dry_run`，但不动
    ///   事件图，也**不**把 job 标完成（B12）：否则关闭 dry-run 后到期消息会因
    ///   「job 已 done、登记表仍 sent」而永远不再被扫描。
    /// * 关闭 dry-run 后，上一阶段暂缓的 `dry_run` job 会在认领前自动重排。
    /// * 失败走 `fail_redaction_job`，由存储层按重试预算决定是否转 `failed`。
    pub async fn process_burn_redactions(&self) -> ApiResult<Vec<String>> {
        if !self.rollout_config.enabled {
            return Ok(Vec::new());
        }

        let Some(redactor) = self.redactor.as_ref() else {
            ::tracing::warn!("阅后即焚 redaction 已开启但未注入 redactor，跳过本轮");
            return Ok(Vec::new());
        };

        let now = current_timestamp_millis();

        // B12：dry-run 关闭后，把此前暂缓的 job 补回队列。必须在认领之前执行，
        // 这样同一轮就能把「曾经 dry-run 过」的到期消息真正焚毁。
        if !self.rollout_config.dry_run {
            match self.storage.requeue_dry_run_redaction_jobs(now).await {
                Ok(count) if count > 0 => {
                    ::tracing::info!(count, "dry-run 已关闭，重新排队此前暂缓的焚毁任务");
                    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                        metrics.burn.record_dry_run_deferred(count);
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    ::tracing::warn!(error = %e, "重新排队 dry-run 焚毁任务失败，下一轮重试");
                }
            }
        }

        // B7：先把崩溃遗留的 `redacting` job 放回队列，再做认领；否则它们会
        // 永远停在进行中，既不会被重试也不会被清理。
        match self.storage.reclaim_stale_redaction_jobs(now - self.rollout_config.redacting_stale_ms).await {
            Ok(count) => {
                if count > 0 {
                    if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                        metrics.burn.record_stale_reclaimed(count);
                    }
                }
            }
            Err(e) => {
                ::tracing::warn!(error = %e, "回收卡在 redacting 的焚毁 redaction job 失败，下一轮重试");
            }
        }

        let jobs = self
            .storage
            .claim_due_redaction_jobs(now, self.rollout_config.redaction_batch.max(1))
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to claim redaction jobs", e))?;

        if jobs.is_empty() {
            self.record_redaction_job_gauges().await;
            return Ok(Vec::new());
        }

        let mut redacted = Vec::with_capacity(jobs.len());
        for job in jobs {
            if self.rollout_config.dry_run {
                // 观察模式：不修改 `burn_events.state`，否则登记表会谎报「已撤回」。
                // B12：也不把 job 标完成，改为 `dry_run`，关闭 dry-run 后可重排补焚。
                ::tracing::info!(
                    event_id = %job.event_id,
                    room_id = %job.room_id,
                    sender = %job.sender,
                    "[burn] redaction dry-run: would redact as author"
                );
                if let Err(e) = self.storage.mark_redaction_job_dry_run(job.id).await {
                    ::tracing::error!(error = %e, job_id = job.id, "Failed to park dry-run redaction job");
                }
                record_redaction_metric("dry_run");
                continue;
            }

            // B15/B25：入队后房间可能已失格（解除好友 / 第三人加入 / 取消私密 /
            // 关闭加密）。真正撤回前再复核一次，覆盖「到期入队」与「执行
            // 撤回」之间的竞态，避免已生效任务继续焚毁。复核以**读者**而非
            // 作者为主体：作者退房不应让任务永久取消，见 B25。
            match self.redaction_still_allowed(&job).await {
                Ok(true) => {}
                Ok(false) => {
                    ::tracing::warn!(
                        event_id = %job.event_id,
                        room_id = %job.room_id,
                        "房间已不满足焚毁准入，取消待执行的撤回任务"
                    );
                    // 撤回成功但日志/状态写失败时 job 会重排，下一轮可能已失格。
                    // 此时事件**已经撤回**，绝不能把登记状态从 `redacted` 降级为
                    // `cancelled`：媒体清理只认 `state='redacted'`，降级后媒体文件
                    // 与其登记行会永久残留，并挡住 `burn_events` 的保留期清理。
                    let registry_state = match self.storage.get_burn_event(&job.event_id).await {
                        Ok(row) => row.map(|r| r.state),
                        Err(e) => {
                            // 读不到状态就不猜，转入重试，避免误降级。
                            ::tracing::warn!(
                                error = %e,
                                event_id = %job.event_id,
                                "读取焚毁登记状态失败，撤回任务转入重试"
                            );
                            record_redaction_metric("state_read_failure");
                            if let Err(store_err) = self.storage.fail_redaction_job(job.id, &e.to_string()).await {
                                ::tracing::error!(
                                    error = %store_err,
                                    job_id = job.id,
                                    "Failed to record registry state read failure"
                                );
                            }
                            continue;
                        }
                    };
                    if matches!(registry_state.as_deref(), Some("redacted" | "media_purged")) {
                        // 已撤回：只补写审计日志（撤回本身幂等），然后收尾。
                        if let Err(e) = self.log_redaction_completed(&job).await {
                            ::tracing::error!(
                                error = %e,
                                event_id = %job.event_id,
                                job_id = job.id,
                                "Event already redacted but the audit log is still missing; job will be retried"
                            );
                            record_redaction_metric("log_write_failure");
                            if let Err(store_err) = self.storage.fail_redaction_job(job.id, &e.to_string()).await {
                                ::tracing::error!(
                                    error = %store_err,
                                    job_id = job.id,
                                    "Failed to record audit-log write failure"
                                );
                            }
                            continue;
                        }
                        if let Err(e) = self.storage.finish_redaction_job(job.id).await {
                            ::tracing::error!(error = %e, job_id = job.id, "Failed to finish redacted job");
                        }
                        record_redaction_metric("cancelled_after_redaction");
                        continue;
                    }
                    if let Err(e) = self.storage.set_burn_event_state(&job.event_id, "cancelled").await {
                        ::tracing::error!(
                            error = %e,
                            event_id = %job.event_id,
                            "Failed to mark cancelled burn event state"
                        );
                    }
                    if let Err(e) = self.storage.finish_redaction_job(job.id).await {
                        ::tracing::error!(error = %e, job_id = job.id, "Failed to finish cancelled redaction job");
                    }
                    record_redaction_metric("cancelled");
                    continue;
                }
                Err(e) => {
                    ::tracing::warn!(
                        error = %e,
                        event_id = %job.event_id,
                        room_id = %job.room_id,
                        "焚毁准入复核失败，撤回任务转入重试"
                    );
                    record_redaction_metric("eligibility_check_failure");
                    if let Err(store_err) = self.storage.fail_redaction_job(job.id, &e.to_string()).await {
                        ::tracing::error!(
                            error = %store_err,
                            job_id = job.id,
                            "Failed to record eligibility check failure"
                        );
                    }
                    continue;
                }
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
                    // B21：审计日志与「真实撤回」同源。撤回成功且登记状态推进后
                    // 才按该事件的读者写日志（幂等），避免出现「日志已记、消息
                    // 未删」。写日志失败则把 job 交回重试——撤回本身是幂等的，
                    // 重跑不会再改事件图，但能补上日志。
                    if let Err(e) = self.log_redaction_completed(&job).await {
                        ::tracing::error!(
                            error = %e,
                            event_id = %job.event_id,
                            job_id = job.id,
                            "Redacted the event but failed to write the burn audit log; job will be retried"
                        );
                        record_redaction_metric("log_write_failure");
                        if let Err(store_err) = self.storage.fail_redaction_job(job.id, &e.to_string()).await {
                            ::tracing::error!(
                                error = %store_err,
                                job_id = job.id,
                                "Failed to record audit-log write failure"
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

        self.record_redaction_job_gauges().await;

        Ok(redacted)
    }

    /// B25：以**该事件的读者**为主体复核撤回是否仍允许执行。
    ///
    /// 旧实现用 `job.sender`（作者）当主体：作者一退房，房间只剩 1 个 joined
    /// 成员，复核必然失格并把任务永久取消，收件人那边消息就永远删不掉。
    /// 只要还有任意一个读者仍满足准入就继续撤回（焚毁是全局删除，不能因为
    /// 某个读者已取消/退房而留下消息）。
    ///
    /// 读者行已被保留期清理（极端积压的历史 job）时回退用作者复核，避免这些
    /// job 因缺少读者信息被无限搁置；正常情况下 pending 行与 job 同事务写入，
    /// 读者一定存在。
    async fn redaction_still_allowed(&self, job: &BurnRedactionJobRow) -> ApiResult<bool> {
        let readers = self
            .storage
            .list_burn_readers(&job.event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to list burn readers", e))?;

        if readers.is_empty() {
            // 没有任何按读者的 pending 行（历史事件 / 行已被保留期清理）时，
            // 退回旧的「以作者为主体」复核，保持 B15 的取消语义不变。
            return self.burn_room_still_eligible(&job.room_id, &job.sender).await;
        }

        for reader in readers {
            if self.burn_redaction_still_allowed(&job.room_id, &reader, &job.sender).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// B21：redaction 成功后，按事件的所有读者写审计日志（幂等）。
    ///
    /// 日志的 `user_id` 是**读者**，与 `/burn/pending` 的合并口径一致；
    /// 同一条事件多次触发时由 `(user_id, event_id)` 唯一约束去重。
    async fn log_redaction_completed(&self, job: &BurnRedactionJobRow) -> ApiResult<()> {
        let readers = self
            .storage
            .list_burn_readers(&job.event_id)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to list burn readers", e))?;
        if readers.is_empty() {
            return Ok(());
        }

        let burned_ts = current_timestamp_millis();
        let entries: Vec<(String, String, String, i64)> =
            readers.into_iter().map(|reader| (reader, job.room_id.clone(), job.event_id.clone(), burned_ts)).collect();

        self.storage
            .log_burned_event_batch(&entries)
            .await
            .map_err(|e| ApiError::internal_with_cause("Failed to write burn audit log", e))
    }

    /// 把 redaction job 队列深度写入 gauge（B16）。
    ///
    /// 指标未安装或查询失败时静默跳过：观测失败不能影响焚毁主流程。
    async fn record_redaction_job_gauges(&self) {
        let Some(metrics) = synapse_common::server_metrics::global_server_metrics() else {
            return;
        };
        match self.storage.redaction_job_stats().await {
            Ok(stats) => {
                metrics.burn.set_redaction_jobs("queued", stats.queued);
                metrics.burn.set_redaction_jobs("redacting", stats.redacting);
                metrics.burn.set_redaction_jobs("dry_run", stats.dry_run);
                metrics.burn.set_redaction_jobs("done", stats.done);
                metrics.burn.set_redaction_jobs("failed", stats.failed);
            }
            Err(e) => {
                ::tracing::warn!(error = %e, "读取焚毁 redaction job 队列深度失败");
            }
        }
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
            .map_err(|e| ApiError::internal_with_cause("Failed to replay failed redaction jobs", e))?;
        if replayed > 0 {
            ::tracing::info!(count = replayed, "管理员重放了失败的阅后即焚撤回任务");
        }
        Ok(replayed)
    }
}
