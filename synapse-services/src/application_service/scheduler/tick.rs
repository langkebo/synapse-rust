//! 单次调度主循环：服务挑选、派发顺序、观测与调度指标回填。

use super::*;

impl ApplicationServiceScheduler {
    pub(super) async fn tick(&self) -> Result<(), ServiceError> {
        let active_services = self
            .manager
            .get_all_active()
            .await
            .map_err(|e| ServiceError::ApplicationServiceListFailed { message: e.to_string() })?;
        // B50: drop per-AS bookkeeping for services that are no longer active
        // (unregistered, or disabled in storage). Otherwise these maps outlive
        // the rows they describe and grow for the lifetime of the process.
        self.prune_inactive_service_state(&active_services).await;
        let statistics = self
            .manager
            .get_statistics()
            .await
            .map_err(|e| ServiceError::ApplicationServiceStatsFailed { message: e.to_string() })?;
        let dispatch_order = self.plan_dispatch_order(&active_services, &statistics).await;

        if dispatch_order.is_empty() {
            return Ok(());
        }

        let mut dispatched_services = 0_usize;
        for candidate in dispatch_order {
            let service = if let Some(service) = active_services.iter().find(|service| service.as_id == candidate.as_id)
            {
                service
            } else {
                continue;
            };

            let observed = self.observe_candidate(candidate).await?;

            // B44: when the persisted disable write failed, `get_all_active`
            // still returns the service. Keep it out of rotation and retry the
            // write on the recoverer backoff instead of re-delivering on every
            // tick.
            if let Some(entry) = self.locally_disabled_entry(&service.as_id).await {
                if !Self::local_disable_holds(entry.failed_at_ms, service.updated_ts) {
                    // An admin touched the row after the failed disable (for
                    // example re-enabled or fixed it): drop the local block,
                    // reset the countdown and resume delivery from a clean
                    // backoff.
                    self.locally_disabled.lock().await.remove(&service.as_id);
                    self.recoverer_record_success(&service.as_id).await;
                    self.reset_consecutive_failures(&service.as_id).await;
                } else {
                    if self.is_recoverer_ready(&service.as_id).await {
                        self.disable_service(service, entry.failures).await;
                    }
                    self.record_scheduler_observation(&service.as_id, observed, SchedulerResult::Backoff, None, None)
                        .await;
                    continue;
                }
            }

            // Concurrency guard: only one delivery at a time per AS.
            if self.is_request_in_flight(&service.as_id).await {
                self.record_scheduler_observation(&service.as_id, observed, SchedulerResult::InFlight, None, None)
                    .await;
                continue;
            }

            // Exponential-backoff check: only retry after the backoff period.
            if !self.is_recoverer_ready(&service.as_id).await {
                self.record_scheduler_observation(&service.as_id, observed, SchedulerResult::Backoff, None, None).await;
                continue;
            }

            if observed.pending_event_count <= 0 && observed.pending_transaction_count <= 0 {
                self.record_scheduler_observation(&service.as_id, observed, SchedulerResult::Idle, Some(0), Some(0))
                    .await;
                continue;
            }

            if dispatched_services >= self.max_services_per_tick {
                self.record_scheduler_observation(
                    &service.as_id,
                    observed,
                    SchedulerResult::CapacityLimited,
                    None,
                    None,
                )
                .await;
                continue;
            }

            // Mark in-flight.
            self.set_request_in_flight(&service.as_id, true).await;

            let start = Instant::now();
            let result = self.manager.process_pending_for_service(&service.as_id, self.max_events_per_txn as i64).await;

            // Clear in-flight flag.
            self.set_request_in_flight(&service.as_id, false).await;

            match result {
                Ok(dispatched) => {
                    dispatched_services += 1;
                    if dispatched > 0 {
                        debug!(
                            as_id = %service.as_id,
                            dispatched,
                            elapsed_ms = start.elapsed().as_millis(),
                            "AS transaction delivered"
                        );
                    }
                    self.reset_consecutive_failures(&service.as_id).await;
                    self.recoverer_record_success(&service.as_id).await;
                    let refreshed = self
                        .observe_candidate(DispatchCandidate {
                            as_id: service.as_id.clone(),
                            priority: observed.priority,
                            pending_transaction_count: observed.pending_transaction_count,
                            pending_event_count: observed.pending_event_count,
                            has_statistics: false,
                        })
                        .await?;
                    self.record_scheduler_observation(
                        &service.as_id,
                        refreshed,
                        SchedulerResult::Dispatched,
                        Some(dispatched as i64),
                        Some(start.elapsed().as_millis() as i64),
                    )
                    .await;
                }
                Err(e) => {
                    dispatched_services += 1;
                    let failures = self.record_failure(&service.as_id).await;
                    self.recoverer_record_failure(&service.as_id).await;
                    warn!(
                        %e,
                        as_id = %service.as_id,
                        consecutive_failures = failures,
                        "AS delivery failed"
                    );
                    let refreshed = self
                        .observe_candidate(DispatchCandidate {
                            as_id: service.as_id.clone(),
                            priority: observed.priority,
                            pending_transaction_count: observed.pending_transaction_count,
                            pending_event_count: observed.pending_event_count,
                            has_statistics: false,
                        })
                        .await?;
                    self.record_scheduler_observation(
                        &service.as_id,
                        refreshed,
                        SchedulerResult::Failed,
                        Some(0),
                        Some(start.elapsed().as_millis() as i64),
                    )
                    .await;

                    if failures >= MAX_CONSECUTIVE_RETRIES {
                        self.disable_service(service, failures).await;
                    }
                }
            }
        }

        Ok(())
    }

    pub(super) async fn plan_dispatch_order(
        &self,
        active_services: &[ApplicationService],
        statistics: &[serde_json::Value],
    ) -> Vec<DispatchCandidate> {
        let start_offset = {
            let mut cursor = self.dispatch_cursor.lock().await;
            let current = *cursor;
            *cursor = cursor.saturating_add(1);
            current
        };

        let mut candidates = self.controller.plan_dispatch_order(active_services, statistics, start_offset);
        if candidates.iter().all(|candidate| candidate.has_statistics) {
            return candidates;
        }

        let mut observed_candidates = Vec::with_capacity(candidates.len());
        for candidate in candidates.drain(..) {
            match self.observe_candidate(candidate).await {
                Ok(observed) if observed.pending_event_count > 0 || observed.pending_transaction_count > 0 => {
                    observed_candidates.push(DispatchCandidate { has_statistics: true, ..observed });
                }
                Ok(_) => {}
                Err(error) => {
                    warn!(%error, "Failed to observe scheduler candidate before dispatch planning");
                }
            }
        }

        TransactionController::sort_candidates(&mut observed_candidates, start_offset);
        observed_candidates
    }

    pub(super) async fn observe_candidate(
        &self,
        candidate: DispatchCandidate,
    ) -> Result<DispatchCandidate, ServiceError> {
        if candidate.has_statistics {
            return Ok(candidate);
        }

        let pending_event_count = self.manager.count_pending_events(&candidate.as_id).await.map_err(|e| {
            ServiceError::ApplicationServiceEventCountFailed { as_id: candidate.as_id.clone(), message: e.to_string() }
        })?;
        let pending_transaction_count =
            self.manager.count_pending_transactions(&candidate.as_id).await.map_err(|e| {
                ServiceError::ApplicationServiceTransactionCountFailed {
                    as_id: candidate.as_id.clone(),
                    message: e.to_string(),
                }
            })?;

        Ok(DispatchCandidate {
            pending_event_count,
            pending_transaction_count,
            has_statistics: false,
            priority: if pending_transaction_count > 0 {
                DispatchPriority::PendingTransaction
            } else {
                DispatchPriority::PendingEvents
            },
            ..candidate
        })
    }

    pub(super) async fn record_scheduler_observation(
        &self,
        as_id: &str,
        observed: DispatchCandidate,
        result: SchedulerResult,
        last_dispatched_events: Option<i64>,
        last_elapsed_ms: Option<i64>,
    ) {
        let tick_ts = current_timestamp_millis().to_string();
        self.set_scheduler_state(as_id, SCHEDULER_STATE_LAST_TICK_TS, &tick_ts).await;
        self.set_scheduler_state(as_id, SCHEDULER_STATE_LAST_RESULT, result.as_str()).await;
        self.set_scheduler_state(as_id, SCHEDULER_STATE_PENDING_EVENT_COUNT, &observed.pending_event_count.to_string())
            .await;
        self.set_scheduler_state(
            as_id,
            SCHEDULER_STATE_PENDING_TRANSACTION_COUNT,
            &observed.pending_transaction_count.to_string(),
        )
        .await;
        self.set_scheduler_state(
            as_id,
            SCHEDULER_STATE_BACKLOG_STATE,
            Self::backlog_state(
                observed.pending_event_count,
                observed.pending_transaction_count,
                self.high_pending_event_threshold,
                self.high_pending_transaction_threshold,
            ),
        )
        .await;
        self.set_scheduler_state(
            as_id,
            SCHEDULER_STATE_TRANSACTION_STATE,
            Self::transaction_state(result, &observed).as_str(),
        )
        .await;

        if let Some(last_dispatched_events) = last_dispatched_events {
            self.set_scheduler_state(
                as_id,
                SCHEDULER_STATE_LAST_DISPATCHED_EVENTS,
                &last_dispatched_events.to_string(),
            )
            .await;
        }
        if let Some(last_elapsed_ms) = last_elapsed_ms {
            self.set_scheduler_state(as_id, SCHEDULER_STATE_LAST_ELAPSED_MS, &last_elapsed_ms.to_string()).await;
        }

        match result {
            SchedulerResult::Dispatched => {
                self.increment_scheduler_counter(as_id, SCHEDULER_STATE_TOTAL_SUCCESS_COUNT).await;
            }
            SchedulerResult::Failed => {
                self.increment_scheduler_counter(as_id, SCHEDULER_STATE_TOTAL_FAILURE_COUNT).await;
            }
            SchedulerResult::Backoff => {
                self.increment_scheduler_counter(as_id, SCHEDULER_STATE_TOTAL_BACKOFF_COUNT).await;
            }
            SchedulerResult::CapacityLimited => {
                self.increment_scheduler_counter(as_id, SCHEDULER_STATE_TOTAL_CAPACITY_LIMITED_COUNT).await;
            }
            SchedulerResult::InFlight => {
                self.increment_scheduler_counter(as_id, SCHEDULER_STATE_TOTAL_IN_FLIGHT_COUNT).await;
            }
            SchedulerResult::Idle => {}
        }
    }

    pub(super) async fn set_scheduler_state(&self, as_id: &str, state_key: &str, state_value: &str) {
        if let Err(error) = self.manager.set_state(as_id, state_key, state_value).await {
            warn!(%error, as_id, state_key, "Failed to persist scheduler state");
        }
    }

    pub(super) async fn increment_scheduler_counter(&self, as_id: &str, state_key: &str) {
        // B49: the increment happens in SQL. The previous read-then-write
        // could drop counts from a concurrent tick or a crash in between.
        if let Err(error) = self.manager.increment_state_counter(as_id, state_key).await {
            warn!(%error, as_id, state_key, "Failed to increment scheduler counter state");
        }
    }

    pub(super) fn backlog_state(
        pending_event_count: i64,
        pending_transaction_count: i64,
        high_pending_event_threshold: i64,
        high_pending_transaction_threshold: i64,
    ) -> &'static str {
        if pending_transaction_count >= high_pending_transaction_threshold
            || pending_event_count >= high_pending_event_threshold
        {
            "high"
        } else if pending_transaction_count > 0 || pending_event_count > 0 {
            "normal"
        } else {
            "idle"
        }
    }

    pub(super) fn transaction_state(result: SchedulerResult, observed: &DispatchCandidate) -> TransactionState {
        match result {
            SchedulerResult::InFlight => TransactionState::InFlight,
            SchedulerResult::Backoff => TransactionState::RetryBackoff,
            SchedulerResult::CapacityLimited => TransactionState::CapacityLimited,
            SchedulerResult::Idle => TransactionState::Idle,
            SchedulerResult::Dispatched | SchedulerResult::Failed => {
                if observed.pending_transaction_count > 0 {
                    TransactionState::PendingTransaction
                } else if observed.pending_event_count > 0 {
                    TransactionState::PendingEvents
                } else {
                    TransactionState::Idle
                }
            }
        }
    }

    // ── Concurrency helpers ─────────────────────────────────────────────
}
