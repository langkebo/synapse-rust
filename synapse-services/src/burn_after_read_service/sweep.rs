//! Background expiry sweep, history purge, and failure bookkeeping.

use super::*;

impl BurnAfterReadService {
    /// See [`process_expired_burns`].
    pub async fn process_expired_burns(&self) -> ApiResult<Vec<BurnEvent>> {
        let now = current_timestamp_millis();

        let expired_rows = self
            .storage
            .get_expired_burns(now)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to get expired burns", e))?;

        if expired_rows.is_empty() {
            return Ok(Vec::new());
        }

        // Each row belongs to exactly one reader, so the audit/mark step stays
        // per-reader and idempotent. The actual redaction is *not* done here:
        // rows are only enqueued into `burn_redaction_jobs` after both writes
        // above succeed, and `process_burn_redactions` performs it later under
        // the explicitly-enabled redaction config. Burning is admitted only for
        // a private, encrypted 1:1 room, so "one reader deletes" cannot reach a
        // third party.
        let log_entries: Vec<(String, String, String, i64)> =
            expired_rows.iter().map(|r| (r.user_id.clone(), r.room_id.clone(), r.event_id.clone(), now)).collect();
        let ids: Vec<i64> = expired_rows.iter().map(|r| r.id).collect();
        // Snapshot the retry counters before `expired_rows` is consumed, so the
        // failure path can decide which rows have exhausted their budget.
        let retry_snapshot: Vec<(i64, i32)> = expired_rows.iter().map(|r| (r.id, r.retry_count)).collect();
        let expired = expired_rows
            .into_iter()
            .map(|r| BurnEvent {
                id: r.id,
                event_id: r.event_id,
                room_id: r.room_id,
                user_id: r.user_id,
                created_ts: r.created_ts,
                delete_ts: r.delete_ts,
                is_processed: r.is_processed,
                is_dead_letter: r.is_dead_letter,
            })
            .collect::<Vec<_>>();

        // Log first, mark second: `log_burned_event_batch` is idempotent
        // (`ON CONFLICT (user_id, event_id) DO NOTHING`), so a failed mark is
        // retried on the next sweep without duplicating audit rows. The reverse
        // order would lose the audit entry for good, because the mark already
        // hides the row from `get_expired_burns`.
        let mut recorded = false;
        if let Err(e) = self.storage.log_burned_event_batch(&log_entries).await {
            ::tracing::error!(
                error = %e,
                count = log_entries.len(),
                "Failed to batch-insert burn log entries; rows stay unprocessed and the next sweep retries"
            );
            self.record_sweep_failure(&retry_snapshot, &e).await;
        } else if let Err(e) = self.storage.mark_burn_processed_batch(&ids).await {
            ::tracing::error!(
                error = %e,
                count = ids.len(),
                "Failed to mark burns processed in batch; rows will be retried next sweep (audit log is idempotent)"
            );
            self.record_sweep_failure(&retry_snapshot, &e).await;
        } else {
            recorded = true;
        }

        // 审计 + 标记都成功后才入队，避免 redaction 先于审计落库导致登记丢失。
        // 入队本身按 event_id 幂等，读者与作者两行都到期时不会重复建 job。
        if recorded {
            self.enqueue_redaction_jobs(&expired).await;
            // 只统计真正落库成功的条数：失败行会在下一轮重试，避免重复计数。
            if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
                metrics.burn.record_sweep_expired(expired.len());
            }
        }

        Ok(expired)
    }

    /// 把到期事件写入 `burn_redaction_jobs`，作者取自 `burn_events` 登记表。
    ///
    /// B8：入队**不**受 redaction 开关影响。灰度关闭期间到期的事件同样要登记
    /// redaction 意图；`process_burn_redactions` 在开关关闭时不会认领，因此 job
    /// 会安静地排队，等开关打开后补做。若在这里因开关关闭而跳过入队，行已经被
    /// `mark_burn_processed_batch` 标成 processed，之后就再也不会被扫描到，事件
    /// 会永久漏删。
    ///
    /// 登记缺失（旧数据 / 明文兜底登记前就到期）时退回事件读取端口取 `sender`；
    /// 两者都拿不到就跳过并告警，绝不用调用者身份兜底——那会退化成「读者撤回
    /// 作者的消息」。
    async fn enqueue_redaction_jobs(&self, expired: &[BurnEvent]) {
        for row in expired {
            let registry_sender = match self.storage.get_burn_event(&row.event_id).await {
                Ok(Some(registry)) => Some(registry.sender),
                Ok(None) => None,
                Err(e) => {
                    ::tracing::warn!(error = %e, event_id = %row.event_id, "无法读取焚毁登记表，尝试从事件兜底取作者");
                    None
                }
            };

            let sender = match registry_sender {
                Some(sender) => Some(sender),
                None => match self.event_reader.as_ref() {
                    Some(reader) => match reader.get_event(&row.room_id, &row.event_id).await {
                        Ok(Some(event)) => event.get("sender").and_then(|v| v.as_str()).map(str::to_owned),
                        Ok(None) => None,
                        Err(e) => {
                            ::tracing::warn!(error = %e, event_id = %row.event_id, "读取事件失败，无法确定 redaction 作者");
                            None
                        }
                    },
                    None => None,
                },
            };

            let Some(sender) = sender else {
                ::tracing::warn!(event_id = %row.event_id, room_id = %row.room_id, "跳过 redaction 入队：找不到原作者");
                continue;
            };

            if let Err(e) = self
                .storage
                .enqueue_redaction_job(&row.event_id, &row.room_id, &sender, current_timestamp_millis())
                .await
            {
                ::tracing::error!(error = %e, event_id = %row.event_id, "Failed to enqueue burn redaction job");
            }
        }
    }

    /// Record a failed sweep attempt for `rows`: bump `retry_count` on every
    /// row and park the ones that reached [`BURN_MAX_RETRY`] as dead letters.
    ///
    /// Best-effort by design: if the bookkeeping write itself fails we log it
    /// and let the next sweep try again, because leaving the rows unprocessed
    /// is already the safe state (they will simply be retried).
    async fn record_sweep_failure(&self, rows: &[(i64, i32)], error: &sqlx::Error) {
        let all_ids: Vec<i64> = rows.iter().map(|(id, _)| *id).collect();
        let dead_ids: Vec<i64> =
            rows.iter().filter(|(_, retry_count)| retry_count + 1 >= BURN_MAX_RETRY).map(|(id, _)| *id).collect();

        if let Err(e) = self.storage.increment_retry_count(&all_ids, &error.to_string()).await {
            ::tracing::error!(
                error = %e,
                count = all_ids.len(),
                "Failed to increment burn retry counters; rows stay unprocessed"
            );
            return;
        }

        if !dead_ids.is_empty() {
            if let Err(e) = self.storage.mark_dead_letter(&dead_ids).await {
                ::tracing::error!(
                    error = %e,
                    count = dead_ids.len(),
                    "Failed to move exhausted burn rows to dead letter; they will be retried next sweep"
                );
            } else {
                ::tracing::warn!(
                    count = dead_ids.len(),
                    max_retry = BURN_MAX_RETRY,
                    "Burn rows exhausted their retry budget and were moved to dead letter"
                );
            }
        }
    }

    /// See [`recover_pending_burns`].
    pub async fn recover_pending_burns(&self) {
        ::tracing::info!("Recovering pending burn-after-read events from database");

        match self.process_expired_burns().await {
            Ok(expired) => {
                if expired.is_empty() {
                    ::tracing::info!(expired_count = 0, "No expired burn events to recover");
                } else {
                    ::tracing::info!(expired_count = expired.len(), "Recovered expired burn events");
                }
            }
            Err(e) => {
                ::tracing::error!(error = %e, "Failed to recover expired burn events");
            }
        }
    }

    /// Delete processed pending rows and burn audit-log rows that have fallen
    /// out of their retention windows. Returns `(purged_pending, purged_log)`.
    pub async fn purge_history(&self) -> ApiResult<(u64, u64)> {
        let now = current_timestamp_millis();
        let pending_cutoff = now - BURN_PENDING_RETENTION_MS;
        let log_cutoff = now - BURN_LOG_RETENTION_MS;

        let purged_pending = self
            .storage
            .purge_processed_burns(pending_cutoff)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to purge processed burns", e))?;
        let purged_log = self
            .storage
            .purge_burn_log(log_cutoff)
            .await
            .map_err(|e| synapse_common::ApiError::internal_with_cause("Failed to purge burn log", e))?;

        Ok((purged_pending, purged_log))
    }

    /// See [`start_burn_processor`].
    pub async fn start_burn_processor(
        self: Arc<Self>,
        shutdown: tokio_util::sync::CancellationToken,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let mut state = self.processor_state.write().await;
        if state.is_running {
            return None;
        }
        state.is_running = true;
        drop(state);

        let service = self.clone();
        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(5));
            let mut purge_interval = tokio::time::interval(tokio::time::Duration::from_secs(BURN_PURGE_INTERVAL_SECS));

            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => {
                        ::tracing::info!("Burn-after-read processor shutting down");
                        break;
                    }
                    _ = interval.tick() => {
                        if let Err(e) = service.process_expired_burns().await {
                            ::tracing::error!(error = %e, "Burn processor error");
                        }
                        // 到期 sweep 入队后立刻在同一 tick 执行 redaction，
                        // 让「到期 → 撤回」延迟不超过一个 5s 周期。
                        match service.process_burn_redactions().await {
                            Ok(redacted) if !redacted.is_empty() => {
                                ::tracing::info!(count = redacted.len(), "Burn redaction pass redacted events");
                            }
                            Ok(_) => {}
                            Err(e) => {
                                ::tracing::error!(error = %e, "Burn redaction error");
                            }
                        }
                        // 宽限期已过的撤回事件在这里清理无引用媒体。
                        match service.purge_burn_media().await {
                            Ok(purged) if purged > 0 => {
                                ::tracing::info!(count = purged, "Burn media purge pass processed events");
                            }
                            Ok(_) => {}
                            Err(e) => {
                                ::tracing::error!(error = %e, "Burn media purge error");
                            }
                        }
                    }
                    _ = purge_interval.tick() => {
                        match service.purge_history().await {
                            Ok((purged_pending, purged_log)) if purged_pending > 0 || purged_log > 0 => {
                                ::tracing::info!(
                                    purged_pending,
                                    purged_log,
                                    "Purged expired burn-after-read history"
                                );
                            }
                            Ok(_) => {}
                            Err(e) => {
                                ::tracing::error!(error = %e, "Burn history purge error");
                            }
                        }
                    }
                }
            }
        });

        ::tracing::info!(
            interval_secs = 5,
            purge_interval_secs = BURN_PURGE_INTERVAL_SECS,
            redaction_enabled = self.redaction_config.enabled,
            redaction_dry_run = self.redaction_config.dry_run,
            media_grace_ms = self.redaction_config.media_grace_ms,
            "Burn-after-read processor started"
        );
        Some(handle)
    }
}
