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

        // Plan B: the server is a per-user *time registry*, not a deleter. Each
        // row belongs to exactly one reader; marking it processed tells that
        // reader's client its deadline has passed. Redacting the event here
        // would delete the single shared room event for *every* member, which
        // is precisely the "one reader deletes for everyone" escalation this
        // path must not have. Physical deletion stays with the retention
        // service, where it is a room-wide policy.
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
        }

        Ok(expired)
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
            "Burn-after-read processor started"
        );
        Some(handle)
    }
}
