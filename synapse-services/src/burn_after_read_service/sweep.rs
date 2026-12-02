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

        // Snapshot the retry counters before the rows are re-collected, so the
        // failure path can decide which rows have exhausted their budget.
        let retry_snapshot: Vec<(i64, i32)> = expired_rows.iter().map(|r| (r.id, r.retry_count)).collect();
        let expired: Vec<BurnEvent> = expired_rows
            .iter()
            .map(|r| BurnEvent {
                id: r.id,
                event_id: r.event_id.clone(),
                room_id: r.room_id.clone(),
                user_id: r.user_id.clone(),
                created_ts: r.created_ts,
                delete_ts: r.delete_ts,
                is_processed: r.is_processed,
                is_dead_letter: r.is_dead_letter,
            })
            .collect();

        // Resolve every event's original author *before* touching the queue.
        // Rows whose author cannot be resolved are no longer silently skipped
        // after being marked processed (P0-2): they are parked as dead letters
        // so the loss is observable and can be compensated.
        let mut processed_ids: Vec<i64> = Vec::with_capacity(expired.len());
        let mut jobs: Vec<BurnRedactionJobSpec> = Vec::with_capacity(expired.len());
        let mut dead_letter_ids: Vec<i64> = Vec::new();
        for row in &expired {
            match self.resolve_redaction_author(row).await {
                Some(sender) => {
                    processed_ids.push(row.id);
                    jobs.push(BurnRedactionJobSpec {
                        event_id: row.event_id.clone(),
                        room_id: row.room_id.clone(),
                        sender,
                        due_ts: now,
                    });
                }
                None => {
                    ::tracing::warn!(
                        event_id = %row.event_id,
                        room_id = %row.room_id,
                        "找不到原作者，焚毁行转 dead-letter，避免永久漏删"
                    );
                    dead_letter_ids.push(row.id);
                }
            }
        }

        let log_entries: Vec<(String, String, String, i64)> =
            expired.iter().map(|r| (r.user_id.clone(), r.room_id.clone(), r.event_id.clone(), now)).collect();

        // Finalize the batch as one unit: audit log + redaction-job enqueue +
        // mark processed + dead-letter. The Postgres store commits all four in
        // a single data-modifying CTE statement, so a crash or error cannot
        // leave a row marked processed without its redaction intent (P0-1);
        // test doubles fall back to the same idempotent sequence.
        if let Err(e) = self.storage.finalize_expired_batch(&log_entries, &processed_ids, &jobs, &dead_letter_ids).await
        {
            ::tracing::error!(
                error = %e,
                count = expired.len(),
                "Failed to finalize expired burn batch; rows stay unprocessed and the next sweep retries"
            );
            self.record_sweep_failure(&retry_snapshot, &e).await;
            return Ok(expired);
        }

        if !dead_letter_ids.is_empty() {
            ::tracing::warn!(count = dead_letter_ids.len(), "焚毁行因找不到原作者被转入 dead-letter，需人工补偿");
        }

        // 只统计真正落库成功的条数：失败行会在下一轮重试，避免重复计数。
        if let Some(metrics) = synapse_common::server_metrics::global_server_metrics() {
            metrics.burn.record_sweep_expired(expired.len());
        }

        Ok(expired)
    }

    /// Resolve the original author of an expired event.
    ///
    /// Prefers the `burn_events` registry (written at send/track time). Falls
    /// back to reading the event itself for legacy rows registered before the
    /// registry existed. Returns `None` when neither source can produce a
    /// sender — the caller must park the row instead of guessing, because using
    /// the reader as the redaction sender would let a reader redact someone
    /// else's message.
    async fn resolve_redaction_author(&self, row: &BurnEvent) -> Option<String> {
        match self.storage.get_burn_event(&row.event_id).await {
            Ok(Some(registry)) => return Some(registry.sender),
            Ok(None) => {}
            Err(e) => {
                ::tracing::warn!(error = %e, event_id = %row.event_id, "无法读取焚毁登记表，尝试从事件兜底取作者");
            }
        }

        let reader = self.event_reader.as_ref()?;
        match reader.get_event(&row.room_id, &row.event_id).await {
            Ok(Some(event)) => event.get("sender").and_then(|v| v.as_str()).map(str::to_owned),
            Ok(None) => None,
            Err(e) => {
                ::tracing::warn!(error = %e, event_id = %row.event_id, "读取事件失败，无法确定 redaction 作者");
                None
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

    /// 启动时补跑一次到期扫描，走与常驻处理器相同的任务管道。
    pub async fn recover_pending_burns(self: Arc<Self>) {
        ::tracing::info!("Recovering pending burn-after-read events from database");

        let pipeline = crate::burn_after_read_service::BurnRedactionPipeline::new(self);
        match pipeline.sweep_expired().await {
            Ok(0) => ::tracing::info!(expired_count = 0, "No expired burn events to recover"),
            Ok(expired_count) => ::tracing::info!(expired_count, "Recovered expired burn events"),
            Err(e) => ::tracing::error!(error = %e, "Failed to recover expired burn events"),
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
        let pipeline = crate::burn_after_read_service::BurnRedactionPipeline::new(self.clone());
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
                        if let Err(e) = pipeline.sweep_expired().await {
                            ::tracing::error!(error = %e, "Burn processor error");
                        }
                        // 到期 sweep 入队后立刻在同一 tick 执行 redaction，
                        // 让「到期 → 撤回」延迟不超过一个 5s 周期。
                        match pipeline.run_jobs().await {
                            Ok(redacted) if redacted > 0 => {
                                ::tracing::info!(count = redacted, "Burn redaction pass redacted events");
                            }
                            Ok(_) => {}
                            Err(e) => {
                                ::tracing::error!(error = %e, "Burn redaction error");
                            }
                        }
                        // 宽限期已过的撤回事件在这里清理无引用媒体。
                        match pipeline.purge_media().await {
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
            processor_enabled = self.rollout_config.processor_enabled,
            redaction_enabled = self.rollout_config.enabled,
            redaction_dry_run = self.rollout_config.dry_run,
            media_grace_ms = self.rollout_config.media_grace_ms,
            "Burn-after-read processor started"
        );
        Some(handle)
    }
}
