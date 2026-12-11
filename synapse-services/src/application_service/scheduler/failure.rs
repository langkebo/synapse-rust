//! 并发闸门与失败处置：在途标记、连续失败计数、本地禁用、退避状态。

use super::*;

impl ApplicationServiceScheduler {
    pub(super) async fn is_request_in_flight(&self, as_id: &str) -> bool {
        self.requests_in_flight.lock().await.get(as_id).copied().unwrap_or(false)
    }

    pub(super) async fn set_request_in_flight(&self, as_id: &str, inflight: bool) {
        let mut map = self.requests_in_flight.lock().await;
        if inflight {
            map.insert(as_id.to_string(), true);
        } else {
            map.remove(as_id);
        }
    }

    // ── Failure tracking + disabling ────────────────────────────────────

    /// Increment and persist the per-AS consecutive failure counter.
    ///
    /// The persisted value is the source of truth: an admin can re-enable a
    /// service and clear the counter between two ticks, so the in-process
    /// mirror must never be used as the base value (B43) — otherwise the first
    /// failure after a re-enable immediately disables the service again. The
    /// increment itself is atomic in storage (B49); the mirror is only updated
    /// for observability, and is the fallback when the counter write fails.
    pub(super) async fn record_failure(&self, as_id: &str) -> u32 {
        match self.manager.increment_state_counter(as_id, SCHEDULER_STATE_CONSECUTIVE_FAILURES).await {
            Ok(count) => {
                let count = u32::try_from(count.max(0)).unwrap_or(u32::MAX);
                self.consecutive_failures.lock().await.insert(as_id.to_string(), count);
                count
            }
            Err(error) => {
                warn!(%error, as_id, "Failed to increment persisted scheduler failure count");
                let cached = self.consecutive_failures.lock().await.get(as_id).copied().unwrap_or(0);
                let count = cached.saturating_add(1);
                self.consecutive_failures.lock().await.insert(as_id.to_string(), count);
                self.set_scheduler_state(as_id, SCHEDULER_STATE_CONSECUTIVE_FAILURES, &count.to_string()).await;
                count
            }
        }
    }

    /// Clear the counter in memory and, only when it could be stale, in storage.
    ///
    /// A service that never failed costs no write per tick; a service that just
    /// recovered costs exactly one. The first success after a restart also
    /// clears a counter left behind by the previous process.
    pub(super) async fn reset_consecutive_failures(&self, as_id: &str) {
        let was_failing = self.consecutive_failures.lock().await.remove(as_id).is_some();
        let first_touch = self.failure_counters_loaded.lock().await.insert(as_id.to_string());
        if !was_failing && !first_touch {
            return;
        }

        let persisted = if was_failing { Some(1) } else { self.load_failure_counter(as_id).await };
        if persisted.is_some_and(|count| count > 0) {
            self.set_scheduler_state(as_id, SCHEDULER_STATE_CONSECUTIVE_FAILURES, "0").await;
        }
    }

    /// Read the persisted counter, marking the service as reconciled.
    ///
    /// Returns `None` when the state read fails, so callers fall back to their
    /// in-process value instead of silently resetting the countdown.
    pub(super) async fn load_failure_counter(&self, as_id: &str) -> Option<u32> {
        self.failure_counters_loaded.lock().await.insert(as_id.to_string());
        match self.manager.get_state(as_id, SCHEDULER_STATE_CONSECUTIVE_FAILURES).await {
            Ok(Some(state)) => Some(state.state_value.trim().parse::<u32>().unwrap_or(0)),
            Ok(None) => Some(0),
            Err(error) => {
                warn!(%error, as_id, "Failed to load persisted scheduler failure count");
                None
            }
        }
    }

    /// Persist the disable decision on the application service row.
    ///
    /// The scheduler used to keep this in a process-local map, which meant a
    /// restart silently re-enabled a failing service and admins could never
    /// see the state. `get_all_active` already filters `is_enabled = TRUE`, so
    /// writing the shared flag is the whole switch; re-enabling stays on the
    /// existing admin update endpoint.
    ///
    /// B44: if the write fails the service stays active, so it is tracked in
    /// [`Self::locally_disabled`] and skipped until the write succeeds or an
    /// admin updates the row.
    pub(super) async fn disable_service(&self, service: &ApplicationService, failures: u32) {
        let as_id = service.as_id.as_str();
        let reason = format!("disabled by scheduler after {failures} consecutive failures");
        match self.manager.update(as_id, UpdateApplicationServiceRequest::new().is_enabled(false)).await {
            Ok(_) => {
                self.locally_disabled.lock().await.remove(as_id);
                self.set_scheduler_state(as_id, APPSERVICE_STATE_DELIVERY_DISABLED_REASON, &reason).await;
                warn!(
                    as_id,
                    failures,
                    max_retries = MAX_CONSECUTIVE_RETRIES,
                    "Disabled application service after consecutive failures"
                );
            }
            Err(error) => {
                let failed_at_ms = current_timestamp_millis();
                self.locally_disabled
                    .lock()
                    .await
                    .insert(as_id.to_string(), LocallyDisabledEntry { failures, failed_at_ms });
                warn!(
                    %error,
                    as_id,
                    failures,
                    "Failed to persist scheduler disable decision; suppressing delivery in-process until the write succeeds"
                );
            }
        }
    }

    pub(super) async fn locally_disabled_entry(&self, as_id: &str) -> Option<LocallyDisabledEntry> {
        self.locally_disabled.lock().await.get(as_id).copied()
    }

    /// Whether a failed disable write should keep suppressing delivery.
    ///
    /// Holds unless the row was updated at or after the failed write (an admin
    /// action), or the row has no `updated_ts` to compare against. Millisecond
    /// granularity makes the equality case ambiguous, so it releases: at worst
    /// one extra delivery attempt is made, never an admin enable is overwritten
    /// (B48).
    pub(super) fn local_disable_holds(failed_at_ms: i64, row_updated_ts: Option<i64>) -> bool {
        row_updated_ts.is_some_and(|updated_ts| updated_ts < failed_at_ms)
    }

    /// Forget per-AS state for services that are no longer in the active set.
    ///
    /// A row disappears from `get_all_active` when it is unregistered or when
    /// `is_enabled` was written to `false`, so this covers both. Persisted
    /// intent (`is_enabled`, the failure counter) still lives in storage, so
    /// re-registering or re-enabling only costs one read to rebuild the
    /// in-process mirrors.
    pub(super) async fn prune_inactive_service_state(&self, active_services: &[ApplicationService]) {
        let active_ids: HashSet<&str> = active_services.iter().map(|service| service.as_id.as_str()).collect();
        self.locally_disabled.lock().await.retain(|as_id, _| active_ids.contains(as_id.as_str()));
        self.consecutive_failures.lock().await.retain(|as_id, _| active_ids.contains(as_id.as_str()));
        self.failure_counters_loaded.lock().await.retain(|as_id| active_ids.contains(as_id.as_str()));
        self.recoverers.lock().await.retain(|as_id, _| active_ids.contains(as_id.as_str()));
        // `requests_in_flight` 每次投递只写 true/false、从不删除，注销的服务会
        // 永久留下一条 `false` 记录；与上面几张表一起按活跃集合收敛。
        self.requests_in_flight.lock().await.retain(|as_id, _| active_ids.contains(as_id.as_str()));
    }

    // ── Recoverer (exponential backoff) ─────────────────────────────────

    pub(super) async fn recoverer_record_failure(&self, as_id: &str) {
        self.recoverers.lock().await.entry(as_id.to_string()).or_insert_with(Recoverer::new).record_failure();
    }

    pub(super) async fn recoverer_record_success(&self, as_id: &str) {
        if let Some(r) = self.recoverers.lock().await.get_mut(as_id) {
            r.record_success();
        }
    }

    pub(super) async fn is_recoverer_ready(&self, as_id: &str) -> bool {
        self.recoverers.lock().await.get(as_id).is_none_or(|r| r.is_ready())
    }

    /// 测试钩子：清空退避状态 = 退避窗口已过，避免端到端测试真实等待指数退避（生产不调用）。
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn reset_recovery_state(&self) {
        self.recoverers.lock().await.clear();
    }
}
