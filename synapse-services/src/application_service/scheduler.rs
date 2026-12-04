//! AS Event Scheduler — automatic push pipeline for Application Services.
//!
//! Reference: [element-hq/synapse](https://github.com/element-hq/synapse) v1.153.0
//!   - `ApplicationServiceScheduler`
//!   - `_ServiceQueuer`
//!   - `_TransactionController`
//!   - `_Recoverer`
//!
//! This module provides the scheduling layer that bridges raw event ingestion
//! with per-AS delivery. When events are created, `enqueue_event` fans them out
//! to matching AS instances. A background ticker periodically drains queued
//! events into transactions and delivers them, with per-AS concurrency control
//! and exponential-backoff recovery.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use synapse_common::current_timestamp_millis;
use synapse_storage::application_service::ApplicationService;
use tokio::sync::Mutex;
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, warn};

use crate::application_service::{ApplicationServiceManager, UpdateApplicationServiceRequest};
use crate::error::ServiceError;

use super::transaction::APPSERVICE_STATE_DELIVERY_DISABLED_REASON;

/// Maximum events per transaction (Synapse default: 100).
const MAX_EVENTS_PER_TRANSACTION: usize = 100;

/// How often the scheduler ticks to flush queues (millis).
const SCHEDULER_TICK_INTERVAL_MS: u64 = 500;

/// Maximum number of consecutive retries before disabling a service.
const MAX_CONSECUTIVE_RETRIES: u32 = 10;

/// Initial backoff duration when a delivery fails (Synapse: 2s).
const RECOVERY_INITIAL_BACKOFF_MS: u64 = 2_000;

/// Maximum backoff duration (Synapse: 1h).
const RECOVERY_MAX_BACKOFF_MS: u64 = 3_600_000;

/// Maximum number of AS instances to actively dispatch in one tick.
const MAX_SERVICES_PER_TICK: usize = 8;

/// Pending event count that marks a service as backlog-heavy.
const HIGH_PENDING_EVENT_THRESHOLD: i64 = 50;

/// Pending transaction count that marks a service as backlog-heavy.
const HIGH_PENDING_TRANSACTION_THRESHOLD: i64 = 2;

/// Constant `SCHEDULER_STATE_LAST_TICK_TS`.
pub(crate) const SCHEDULER_STATE_LAST_TICK_TS: &str = "scheduler_last_tick_ts";
/// Constant `SCHEDULER_STATE_LAST_RESULT`.
pub(crate) const SCHEDULER_STATE_LAST_RESULT: &str = "scheduler_last_result";
/// Constant `SCHEDULER_STATE_PENDING_EVENT_COUNT`.
pub(crate) const SCHEDULER_STATE_PENDING_EVENT_COUNT: &str = "scheduler_pending_event_count";
/// Constant `SCHEDULER_STATE_PENDING_TRANSACTION_COUNT`.
pub(crate) const SCHEDULER_STATE_PENDING_TRANSACTION_COUNT: &str = "scheduler_pending_transaction_count";
/// Constant `SCHEDULER_STATE_BACKLOG_STATE`.
pub(crate) const SCHEDULER_STATE_BACKLOG_STATE: &str = "scheduler_backlog_state";
/// Constant `SCHEDULER_STATE_TRANSACTION_STATE`.
pub(crate) const SCHEDULER_STATE_TRANSACTION_STATE: &str = "scheduler_transaction_state";
/// Constant `SCHEDULER_STATE_LAST_DISPATCHED_EVENTS`.
pub(crate) const SCHEDULER_STATE_LAST_DISPATCHED_EVENTS: &str = "scheduler_last_dispatched_events";
/// Constant `SCHEDULER_STATE_LAST_ELAPSED_MS`.
pub(crate) const SCHEDULER_STATE_LAST_ELAPSED_MS: &str = "scheduler_last_elapsed_ms";
/// Constant `SCHEDULER_STATE_TOTAL_SUCCESS_COUNT`.
pub(crate) const SCHEDULER_STATE_TOTAL_SUCCESS_COUNT: &str = "scheduler_total_success_count";
/// Constant `SCHEDULER_STATE_TOTAL_FAILURE_COUNT`.
pub(crate) const SCHEDULER_STATE_TOTAL_FAILURE_COUNT: &str = "scheduler_total_failure_count";
/// Constant `SCHEDULER_STATE_TOTAL_BACKOFF_COUNT`.
pub(crate) const SCHEDULER_STATE_TOTAL_BACKOFF_COUNT: &str = "scheduler_total_backoff_count";
/// Constant `SCHEDULER_STATE_TOTAL_CAPACITY_LIMITED_COUNT`.
pub(crate) const SCHEDULER_STATE_TOTAL_CAPACITY_LIMITED_COUNT: &str = "scheduler_total_capacity_limited_count";
/// Constant `SCHEDULER_STATE_TOTAL_IN_FLIGHT_COUNT`.
pub(crate) const SCHEDULER_STATE_TOTAL_IN_FLIGHT_COUNT: &str = "scheduler_total_in_flight_count";
/// Persisted per-AS consecutive failure count, so a restart resumes the
/// disable-after-N countdown instead of silently zeroing it.
pub(crate) const SCHEDULER_STATE_CONSECUTIVE_FAILURES: &str = "scheduler_consecutive_failures";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DispatchPriority {
    PendingTransaction,
    PendingEvents,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DispatchCandidate {
    as_id: String,
    priority: DispatchPriority,
    pending_transaction_count: i64,
    pending_event_count: i64,
    has_statistics: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchedulerResult {
    Dispatched,
    Idle,
    Backoff,
    CapacityLimited,
    InFlight,
    Failed,
}

impl SchedulerResult {
    fn as_str(self) -> &'static str {
        match self {
            Self::Dispatched => "dispatched",
            Self::Idle => "idle",
            Self::Backoff => "backoff",
            Self::CapacityLimited => "capacity_limited",
            Self::InFlight => "in_flight",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransactionState {
    Idle,
    PendingEvents,
    PendingTransaction,
    RetryBackoff,
    InFlight,
    CapacityLimited,
}

impl TransactionState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::PendingEvents => "pending_events",
            Self::PendingTransaction => "pending_transaction",
            Self::RetryBackoff => "retry_backoff",
            Self::InFlight => "in_flight",
            Self::CapacityLimited => "capacity_limited",
        }
    }
}

#[derive(Default)]
struct TransactionController;

impl TransactionController {
    fn sort_candidates(candidates: &mut [DispatchCandidate], start_offset: usize) {
        candidates.sort_by(|left, right| {
            left.priority
                .cmp(&right.priority)
                .then_with(|| right.pending_transaction_count.cmp(&left.pending_transaction_count))
                .then_with(|| right.pending_event_count.cmp(&left.pending_event_count))
                .then_with(|| left.as_id.cmp(&right.as_id))
        });

        if candidates.len() <= 1 {
            return;
        }

        // Preserve priority buckets while still rotating peers inside each bucket.
        // A pending-transaction candidate must never be rotated behind a
        // pending-events-only candidate just because the round-robin cursor moved.
        let mut bucket_start = 0;
        while bucket_start < candidates.len() {
            let bucket_priority = candidates[bucket_start].priority;
            let mut bucket_end = bucket_start + 1;
            while bucket_end < candidates.len() && candidates[bucket_end].priority == bucket_priority {
                bucket_end += 1;
            }

            let bucket_len = bucket_end - bucket_start;
            if bucket_len > 1 {
                let rotate_by = start_offset % bucket_len;
                candidates[bucket_start..bucket_end].rotate_left(rotate_by);
            }

            bucket_start = bucket_end;
        }
    }

    fn plan_dispatch_order(
        &self,
        active_services: &[ApplicationService],
        statistics: &[serde_json::Value],
        start_offset: usize,
    ) -> Vec<DispatchCandidate> {
        let active_service_ids: HashSet<&str> = active_services.iter().map(|service| service.as_id.as_str()).collect();
        let stats_by_as_id: HashMap<&str, (i64, i64)> = statistics
            .iter()
            .filter_map(|entry| {
                let as_id = entry.get("as_id")?.as_str()?;
                if !active_service_ids.contains(as_id) {
                    return None;
                }

                Some((
                    as_id,
                    (
                        entry.get("pending_transaction_count").and_then(|value| value.as_i64()).unwrap_or(0),
                        entry.get("pending_event_count").and_then(|value| value.as_i64()).unwrap_or(0),
                    ),
                ))
            })
            .collect();

        let mut candidates: Vec<DispatchCandidate> = active_services
            .iter()
            .filter_map(|service| {
                let (pending_transaction_count, pending_event_count) =
                    stats_by_as_id.get(service.as_id.as_str()).copied().unwrap_or((0, 0));

                if stats_by_as_id.contains_key(service.as_id.as_str())
                    && pending_transaction_count <= 0
                    && pending_event_count <= 0
                {
                    return None;
                }

                let priority = if pending_transaction_count > 0 {
                    DispatchPriority::PendingTransaction
                } else {
                    DispatchPriority::PendingEvents
                };

                Some(DispatchCandidate {
                    as_id: service.as_id.clone(),
                    priority,
                    pending_transaction_count,
                    pending_event_count,
                    has_statistics: stats_by_as_id.contains_key(service.as_id.as_str()),
                })
            })
            .collect();

        if candidates.is_empty() {
            candidates = active_services
                .iter()
                .map(|service| DispatchCandidate {
                    as_id: service.as_id.clone(),
                    priority: DispatchPriority::PendingEvents,
                    pending_transaction_count: 0,
                    pending_event_count: 0,
                    has_statistics: false,
                })
                .collect();
        }

        Self::sort_candidates(&mut candidates, start_offset);

        candidates
    }
}

// ── Recoverer ────────────────────────────────────────────────────────────────

/// Per-AS exponential-backoff recoverer.
///
/// Tracks the last failure timestamp and computes how long the scheduler
/// should wait before retrying delivery to a given application service.
/// Modeled after Synapse's `_Recoverer`.
#[derive(Debug, Clone)]
struct Recoverer {
    /// When the last failure occurred (system monotonic time).
    last_failure: Instant,
    /// Current backoff duration, doubles on each consecutive failure.
    backoff: Duration,
    /// Maximum backoff cap.
    max_backoff: Duration,
}

impl Recoverer {
    fn new() -> Self {
        Self {
            last_failure: Instant::now(),
            backoff: Duration::from_millis(RECOVERY_INITIAL_BACKOFF_MS),
            max_backoff: Duration::from_millis(RECOVERY_MAX_BACKOFF_MS),
        }
    }

    /// Record a failure and increase the backoff (exponential, capped).
    fn record_failure(&mut self) {
        self.last_failure = Instant::now();
        self.backoff = (self.backoff * 2).min(self.max_backoff);
    }

    /// Record a successful delivery — reset backoff to initial.
    fn record_success(&mut self) {
        self.backoff = Duration::from_millis(RECOVERY_INITIAL_BACKOFF_MS);
    }

    /// Returns `true` when enough time has elapsed since the last failure
    /// to warrant another delivery attempt.
    fn is_ready(&self) -> bool {
        self.last_failure.elapsed() >= self.backoff
    }
}

// ── Public API ──────────────────────────────────────────────────────────────

/// Failure count plus the wall-clock time a local-only disable was recorded,
/// used to release the block after an admin update.
///
/// The release test is "row `updated_ts` is not older than the failed write"
/// rather than equality against the pre-write `updated_ts`: with millisecond
/// granularity an admin update and the failed write can land in the same
/// millisecond, and equality would then keep suppressing delivery over an
/// admin enable (B48). A one-sided test can only err towards resuming
/// delivery, never towards overwriting an admin decision.
#[derive(Debug, Clone, Copy)]
struct LocallyDisabledEntry {
    failures: u32,
    failed_at_ms: i64,
}

/// Schedules automatic event delivery for all active application services.
///
/// Call [`ApplicationServiceScheduler::start`] once during server startup.
/// The scheduler runs a background tick loop that periodically drains per-AS
/// event queues into transactions and delivers them via HTTP.
///
/// Features:
/// - Per-AS concurrency control (one delivery at a time per service).
/// - Exponential-backoff recovery on delivery failure.
/// - Automatic disable after `MAX_CONSECUTIVE_RETRIES` consecutive failures,
///   persisted on the application service row so it survives restarts.
pub struct ApplicationServiceScheduler {
    manager: Arc<ApplicationServiceManager>,
    controller: TransactionController,

    /// Per-AS concurrency guard: true while a delivery is in flight.
    requests_in_flight: Mutex<HashMap<String, bool>>,

    /// Per-AS consecutive failure counter (mirrored to
    /// [`SCHEDULER_STATE_CONSECUTIVE_FAILURES`] so restarts resume the count).
    consecutive_failures: Mutex<HashMap<String, u32>>,

    /// AS ids whose persisted failure counter has been reconciled by this
    /// process. Keeps the lazy load to one read per service per process.
    failure_counters_loaded: Mutex<HashSet<String>>,

    /// B44 fallback: AS ids this process has taken out of delivery rotation
    /// because persisting `is_enabled = false` failed. Maps the service id to
    /// its failure count and the time the write failed, so an admin update can
    /// release the local block.
    locally_disabled: Mutex<HashMap<String, LocallyDisabledEntry>>,

    /// Per-AS exponential-backoff recoverer.
    recoverers: Mutex<HashMap<String, Recoverer>>,

    /// Per-AS round-robin cursor used when multiple services are ready.
    dispatch_cursor: Mutex<usize>,

    /// How many events to batch into one transaction.
    max_events_per_txn: usize,

    /// Scheduler tick interval in milliseconds.
    tick_interval_ms: u64,

    /// Maximum number of services the scheduler should actively dispatch in one tick.
    max_services_per_tick: usize,

    /// Threshold beyond which pending events are considered backlog-heavy.
    high_pending_event_threshold: i64,

    /// Threshold beyond which pending transactions are considered backlog-heavy.
    high_pending_transaction_threshold: i64,

    /// Prevent duplicate background loops on the same scheduler instance.
    started: AtomicBool,
}

impl ApplicationServiceScheduler {
    /// Create a new scheduler backed by the given [`ApplicationServiceManager`].
    pub fn new(manager: Arc<ApplicationServiceManager>) -> Self {
        Self::with_capacity_options(
            manager,
            MAX_EVENTS_PER_TRANSACTION,
            SCHEDULER_TICK_INTERVAL_MS,
            MAX_SERVICES_PER_TICK,
            HIGH_PENDING_EVENT_THRESHOLD,
            HIGH_PENDING_TRANSACTION_THRESHOLD,
        )
    }

    /// See [`with_options`].
    pub fn with_options(
        manager: Arc<ApplicationServiceManager>,
        max_events_per_txn: usize,
        tick_interval_ms: u64,
    ) -> Self {
        Self::with_capacity_options(
            manager,
            max_events_per_txn,
            tick_interval_ms,
            MAX_SERVICES_PER_TICK,
            HIGH_PENDING_EVENT_THRESHOLD,
            HIGH_PENDING_TRANSACTION_THRESHOLD,
        )
    }

    /// 用配置的**每 tick 派发容量**构造调度器（生产接线用）。
    ///
    /// 这是上游 `task_scheduler.max_concurrent_tasks`（默认 5）在本仓的落点：
    /// 本仓没有上游那个通用的 `TaskScheduler`，与之最接近的容量旋钮就是本调度器
    /// 的「一次 tick 最多派发多少个 AS」。**两者语义并不完全等价** —— 上游限制的是
    /// 同时在跑的任务数，本仓 tick 内是**顺序** `await`（每 tick 至多派发
    /// `max_services_per_tick` 个 AS），故该值约束的是"每 tick 的派发量"而非
    /// "同时在飞的投递数"（见 `max_services_per_tick` 字段注释）。
    pub fn with_max_services_per_tick(manager: Arc<ApplicationServiceManager>, max_services_per_tick: usize) -> Self {
        Self::with_capacity_options(
            manager,
            MAX_EVENTS_PER_TRANSACTION,
            SCHEDULER_TICK_INTERVAL_MS,
            max_services_per_tick,
            HIGH_PENDING_EVENT_THRESHOLD,
            HIGH_PENDING_TRANSACTION_THRESHOLD,
        )
    }

    /// See [`with_capacity_options`].
    pub fn with_capacity_options(
        manager: Arc<ApplicationServiceManager>,
        max_events_per_txn: usize,
        tick_interval_ms: u64,
        max_services_per_tick: usize,
        high_pending_event_threshold: i64,
        high_pending_transaction_threshold: i64,
    ) -> Self {
        Self {
            manager,
            controller: TransactionController,
            requests_in_flight: Mutex::new(HashMap::new()),
            consecutive_failures: Mutex::new(HashMap::new()),
            failure_counters_loaded: Mutex::new(HashSet::new()),
            locally_disabled: Mutex::new(HashMap::new()),
            recoverers: Mutex::new(HashMap::new()),
            dispatch_cursor: Mutex::new(0),
            max_events_per_txn: max_events_per_txn.max(1),
            tick_interval_ms: tick_interval_ms.max(1),
            max_services_per_tick: max_services_per_tick.max(1),
            high_pending_event_threshold: high_pending_event_threshold.max(1),
            high_pending_transaction_threshold: high_pending_transaction_threshold.max(1),
            started: AtomicBool::new(false),
        }
    }

    /// Start the background tick loop. Returns immediately; the loop runs on a
    /// spawned `tokio` task.
    ///
    /// The ticker uses `MissedTickBehavior::Delay` so that backpressure
    /// (slow I/O) does not cause bursts.
    pub fn start(
        self: Arc<Self>,
        shutdown: tokio_util::sync::CancellationToken,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if self.started.swap(true, Ordering::SeqCst) {
            debug!("AS scheduler already started; skipping duplicate start");
            return None;
        }

        let tick_interval_ms = self.tick_interval_ms;
        let max_events_per_txn = self.max_events_per_txn;
        let max_services_per_tick = self.max_services_per_tick;
        let scheduler = self;

        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(tick_interval_ms));
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => {
                        info!("AS scheduler shutting down");
                        break;
                    }
                    _ = interval.tick() => {
                        if let Err(e) = scheduler.tick().await {
                            warn!(error = %e, "AS scheduler tick failed");
                        }
                    }
                }
            }
        });

        info!(
            tick_interval_ms,
            max_events_per_txn,
            max_services_per_tick,
            recovery_initial_backoff_ms = RECOVERY_INITIAL_BACKOFF_MS,
            recovery_max_backoff_ms = RECOVERY_MAX_BACKOFF_MS,
            max_consecutive_retries = MAX_CONSECUTIVE_RETRIES,
            "AS scheduler started"
        );

        Some(handle)
    }

    /// See [`run_once`].
    pub async fn run_once(&self) -> Result<(), ServiceError> {
        self.tick().await
    }

    // ── Tick logic ──────────────────────────────────────────────────────

    async fn tick(&self) -> Result<(), ServiceError> {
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

    async fn plan_dispatch_order(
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

    async fn observe_candidate(&self, candidate: DispatchCandidate) -> Result<DispatchCandidate, ServiceError> {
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

    async fn record_scheduler_observation(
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

    async fn set_scheduler_state(&self, as_id: &str, state_key: &str, state_value: &str) {
        if let Err(error) = self.manager.set_state(as_id, state_key, state_value).await {
            warn!(%error, as_id, state_key, "Failed to persist scheduler state");
        }
    }

    async fn increment_scheduler_counter(&self, as_id: &str, state_key: &str) {
        // B49: the increment happens in SQL. The previous read-then-write
        // could drop counts from a concurrent tick or a crash in between.
        if let Err(error) = self.manager.increment_state_counter(as_id, state_key).await {
            warn!(%error, as_id, state_key, "Failed to increment scheduler counter state");
        }
    }

    fn backlog_state(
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

    fn transaction_state(result: SchedulerResult, observed: &DispatchCandidate) -> TransactionState {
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

    async fn is_request_in_flight(&self, as_id: &str) -> bool {
        self.requests_in_flight.lock().await.get(as_id).copied().unwrap_or(false)
    }

    async fn set_request_in_flight(&self, as_id: &str, inflight: bool) {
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
    async fn record_failure(&self, as_id: &str) -> u32 {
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
    async fn reset_consecutive_failures(&self, as_id: &str) {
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
    async fn load_failure_counter(&self, as_id: &str) -> Option<u32> {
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
    async fn disable_service(&self, service: &ApplicationService, failures: u32) {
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

    async fn locally_disabled_entry(&self, as_id: &str) -> Option<LocallyDisabledEntry> {
        self.locally_disabled.lock().await.get(as_id).copied()
    }

    /// Whether a failed disable write should keep suppressing delivery.
    ///
    /// Holds unless the row was updated at or after the failed write (an admin
    /// action), or the row has no `updated_ts` to compare against. Millisecond
    /// granularity makes the equality case ambiguous, so it releases: at worst
    /// one extra delivery attempt is made, never an admin enable is overwritten
    /// (B48).
    fn local_disable_holds(failed_at_ms: i64, row_updated_ts: Option<i64>) -> bool {
        row_updated_ts.is_some_and(|updated_ts| updated_ts < failed_at_ms)
    }

    /// Forget per-AS state for services that are no longer in the active set.
    ///
    /// A row disappears from `get_all_active` when it is unregistered or when
    /// `is_enabled` was written to `false`, so this covers both. Persisted
    /// intent (`is_enabled`, the failure counter) still lives in storage, so
    /// re-registering or re-enabling only costs one read to rebuild the
    /// in-process mirrors.
    async fn prune_inactive_service_state(&self, active_services: &[ApplicationService]) {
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

    async fn recoverer_record_failure(&self, as_id: &str) {
        self.recoverers.lock().await.entry(as_id.to_string()).or_insert_with(Recoverer::new).record_failure();
    }

    async fn recoverer_record_success(&self, as_id: &str) {
        if let Some(r) = self.recoverers.lock().await.get_mut(as_id) {
            r.record_success();
        }
    }

    async fn is_recoverer_ready(&self, as_id: &str) -> bool {
        self.recoverers.lock().await.get(as_id).is_none_or(|r| r.is_ready())
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_constants() {
        assert_eq!(MAX_EVENTS_PER_TRANSACTION, 100);
        assert_eq!(SCHEDULER_TICK_INTERVAL_MS, 500);
        assert_eq!(MAX_CONSECUTIVE_RETRIES, 10);
        assert_eq!(RECOVERY_INITIAL_BACKOFF_MS, 2_000);
        assert_eq!(RECOVERY_MAX_BACKOFF_MS, 3_600_000);
        assert_eq!(MAX_SERVICES_PER_TICK, 8);
        assert_eq!(HIGH_PENDING_EVENT_THRESHOLD, 50);
        assert_eq!(HIGH_PENDING_TRANSACTION_THRESHOLD, 2);
    }

    #[test]
    fn test_backlog_state_uses_thresholds() {
        assert_eq!(
            ApplicationServiceScheduler::backlog_state(
                0,
                0,
                HIGH_PENDING_EVENT_THRESHOLD,
                HIGH_PENDING_TRANSACTION_THRESHOLD
            ),
            "idle"
        );
        assert_eq!(
            ApplicationServiceScheduler::backlog_state(
                1,
                0,
                HIGH_PENDING_EVENT_THRESHOLD,
                HIGH_PENDING_TRANSACTION_THRESHOLD
            ),
            "normal"
        );
        assert_eq!(ApplicationServiceScheduler::backlog_state(50, 0, 50, HIGH_PENDING_TRANSACTION_THRESHOLD), "high");
        assert_eq!(ApplicationServiceScheduler::backlog_state(0, 2, HIGH_PENDING_EVENT_THRESHOLD, 2), "high");
    }

    #[test]
    fn test_backlog_state_default_threshold_boundaries() {
        assert_eq!(
            ApplicationServiceScheduler::backlog_state(
                HIGH_PENDING_EVENT_THRESHOLD - 1,
                0,
                HIGH_PENDING_EVENT_THRESHOLD,
                HIGH_PENDING_TRANSACTION_THRESHOLD
            ),
            "normal"
        );
        assert_eq!(
            ApplicationServiceScheduler::backlog_state(
                HIGH_PENDING_EVENT_THRESHOLD,
                0,
                HIGH_PENDING_EVENT_THRESHOLD,
                HIGH_PENDING_TRANSACTION_THRESHOLD
            ),
            "high"
        );
        assert_eq!(
            ApplicationServiceScheduler::backlog_state(
                0,
                HIGH_PENDING_TRANSACTION_THRESHOLD - 1,
                HIGH_PENDING_EVENT_THRESHOLD,
                HIGH_PENDING_TRANSACTION_THRESHOLD
            ),
            "normal"
        );
        assert_eq!(
            ApplicationServiceScheduler::backlog_state(
                0,
                HIGH_PENDING_TRANSACTION_THRESHOLD,
                HIGH_PENDING_EVENT_THRESHOLD,
                HIGH_PENDING_TRANSACTION_THRESHOLD
            ),
            "high"
        );
    }

    #[test]
    fn test_backlog_state_more_aggressive_thresholds_escalate_same_load() {
        let default_event_state = ApplicationServiceScheduler::backlog_state(
            25,
            0,
            HIGH_PENDING_EVENT_THRESHOLD,
            HIGH_PENDING_TRANSACTION_THRESHOLD,
        );
        let aggressive_event_state =
            ApplicationServiceScheduler::backlog_state(25, 0, 25, HIGH_PENDING_TRANSACTION_THRESHOLD);
        assert_eq!(default_event_state, "normal");
        assert_eq!(aggressive_event_state, "high");

        let default_transaction_state = ApplicationServiceScheduler::backlog_state(
            0,
            1,
            HIGH_PENDING_EVENT_THRESHOLD,
            HIGH_PENDING_TRANSACTION_THRESHOLD,
        );
        let aggressive_transaction_state =
            ApplicationServiceScheduler::backlog_state(0, 1, HIGH_PENDING_EVENT_THRESHOLD, 1);
        assert_eq!(default_transaction_state, "normal");
        assert_eq!(aggressive_transaction_state, "high");
    }

    #[test]
    fn test_transaction_state_reflects_scheduler_result_and_pending_work() {
        let pending_events = DispatchCandidate {
            as_id: "alpha".to_owned(),
            priority: DispatchPriority::PendingEvents,
            pending_transaction_count: 0,
            pending_event_count: 2,
            has_statistics: true,
        };
        let pending_txn = DispatchCandidate {
            as_id: "beta".to_owned(),
            priority: DispatchPriority::PendingTransaction,
            pending_transaction_count: 1,
            pending_event_count: 2,
            has_statistics: true,
        };

        assert_eq!(
            ApplicationServiceScheduler::transaction_state(SchedulerResult::Dispatched, &pending_events),
            TransactionState::PendingEvents
        );
        assert_eq!(
            ApplicationServiceScheduler::transaction_state(SchedulerResult::Failed, &pending_txn),
            TransactionState::PendingTransaction
        );
        assert_eq!(
            ApplicationServiceScheduler::transaction_state(SchedulerResult::Backoff, &pending_txn),
            TransactionState::RetryBackoff
        );
        assert_eq!(
            ApplicationServiceScheduler::transaction_state(SchedulerResult::CapacityLimited, &pending_events),
            TransactionState::CapacityLimited
        );
        assert_eq!(
            ApplicationServiceScheduler::transaction_state(
                SchedulerResult::Idle,
                &DispatchCandidate { pending_transaction_count: 0, pending_event_count: 0, ..pending_events }
            ),
            TransactionState::Idle
        );
    }

    #[test]
    fn test_recoverer_backoff_grows_exponentially() {
        let mut r = Recoverer::new();
        assert_eq!(r.backoff, Duration::from_millis(2_000)); // initial

        r.record_failure();
        assert_eq!(r.backoff, Duration::from_millis(4_000));

        r.record_failure();
        assert_eq!(r.backoff, Duration::from_millis(8_000));

        r.record_success();
        assert_eq!(r.backoff, Duration::from_millis(2_000)); // reset
    }

    #[test]
    fn test_recoverer_backoff_capped() {
        let mut r = Recoverer::new();
        // Record enough failures to exceed the max.
        for _ in 0..20 {
            r.record_failure();
        }
        assert_eq!(r.backoff, Duration::from_millis(RECOVERY_MAX_BACKOFF_MS));
    }

    #[test]
    fn test_recoverer_ready_after_backoff() {
        let mut r = Recoverer::new();
        // Simulate a failure in the past.
        r.last_failure = Instant::now() - Duration::from_millis(RECOVERY_INITIAL_BACKOFF_MS + 100);
        assert!(r.is_ready());

        // Simulate a recent failure.
        r.last_failure = Instant::now();
        assert!(!r.is_ready());
    }

    #[test]
    fn test_transaction_controller_prioritizes_pending_transactions() {
        let controller = TransactionController;
        let services = vec![
            ApplicationService {
                id: 1,
                as_id: "alpha".to_string(),
                url: Some("http://localhost".to_string()),
                as_token: "a".to_string(),
                hs_token: "b".to_string(),
                sender_localpart: "@alpha:example.com".to_string(),
                is_enabled: true,
                is_rate_limited: false,
                protocols: vec![],
                namespaces: serde_json::json!({}),
                created_ts: 0,
                updated_ts: None,
                description: None,
                api_key: None,
                config: serde_json::json!({}),
            },
            ApplicationService {
                id: 2,
                as_id: "beta".to_string(),
                url: Some("http://localhost".to_string()),
                as_token: "a".to_string(),
                hs_token: "b".to_string(),
                sender_localpart: "@beta:example.com".to_string(),
                is_enabled: true,
                is_rate_limited: false,
                protocols: vec![],
                namespaces: serde_json::json!({}),
                created_ts: 0,
                updated_ts: None,
                description: None,
                api_key: None,
                config: serde_json::json!({}),
            },
        ];
        let statistics = vec![
            serde_json::json!({
                "as_id": "beta",
                "pending_transaction_count": 0,
                "pending_event_count": 5
            }),
            serde_json::json!({
                "as_id": "alpha",
                "pending_transaction_count": 1,
                "pending_event_count": 1
            }),
        ];

        let candidates = controller.plan_dispatch_order(&services, &statistics, 0);
        assert_eq!(candidates[0].as_id, "alpha");
        assert_eq!(candidates[0].priority, DispatchPriority::PendingTransaction);
        assert_eq!(candidates[1].as_id, "beta");
    }

    #[test]
    fn test_transaction_controller_rotates_ready_services() {
        let controller = TransactionController;
        let services = vec![
            ApplicationService {
                id: 1,
                as_id: "alpha".to_string(),
                url: Some("http://localhost".to_string()),
                as_token: "a".to_string(),
                hs_token: "b".to_string(),
                sender_localpart: "@alpha:example.com".to_string(),
                is_enabled: true,
                is_rate_limited: false,
                protocols: vec![],
                namespaces: serde_json::json!({}),
                created_ts: 0,
                updated_ts: None,
                description: None,
                api_key: None,
                config: serde_json::json!({}),
            },
            ApplicationService {
                id: 2,
                as_id: "beta".to_string(),
                url: Some("http://localhost".to_string()),
                as_token: "a".to_string(),
                hs_token: "b".to_string(),
                sender_localpart: "@beta:example.com".to_string(),
                is_enabled: true,
                is_rate_limited: false,
                protocols: vec![],
                namespaces: serde_json::json!({}),
                created_ts: 0,
                updated_ts: None,
                description: None,
                api_key: None,
                config: serde_json::json!({}),
            },
        ];
        let statistics = vec![
            serde_json::json!({
                "as_id": "alpha",
                "pending_transaction_count": 0,
                "pending_event_count": 2
            }),
            serde_json::json!({
                "as_id": "beta",
                "pending_transaction_count": 0,
                "pending_event_count": 1
            }),
        ];

        let rotated = controller.plan_dispatch_order(&services, &statistics, 1);
        assert_eq!(rotated[0].as_id, "beta");
        assert_eq!(rotated[1].as_id, "alpha");
    }

    #[test]
    fn test_local_disable_holds_only_until_row_is_touched() {
        let failed_at = 1_000_i64;
        // Row untouched since before the failed write: keep suppressing.
        assert!(ApplicationServiceScheduler::local_disable_holds(failed_at, Some(failed_at - 1)));
        // Admin update strictly after the failed write releases the block.
        assert!(!ApplicationServiceScheduler::local_disable_holds(failed_at, Some(failed_at + 1)));
        // Same-millisecond update is ambiguous; release rather than risk
        // suppressing an admin enable (B48).
        assert!(!ApplicationServiceScheduler::local_disable_holds(failed_at, Some(failed_at)));
        // No timestamp to compare: release.
        assert!(!ApplicationServiceScheduler::local_disable_holds(failed_at, None));
    }

    #[test]
    fn test_transaction_controller_rotation_preserves_priority_buckets() {
        let controller = TransactionController;
        let services = vec![
            ApplicationService {
                id: 1,
                as_id: "alpha".to_string(),
                url: Some("http://localhost".to_string()),
                as_token: "a".to_string(),
                hs_token: "b".to_string(),
                sender_localpart: "@alpha:example.com".to_string(),
                is_enabled: true,
                is_rate_limited: false,
                protocols: vec![],
                namespaces: serde_json::json!({}),
                created_ts: 0,
                updated_ts: None,
                description: None,
                api_key: None,
                config: serde_json::json!({}),
            },
            ApplicationService {
                id: 2,
                as_id: "beta".to_string(),
                url: Some("http://localhost".to_string()),
                as_token: "a".to_string(),
                hs_token: "b".to_string(),
                sender_localpart: "@beta:example.com".to_string(),
                is_enabled: true,
                is_rate_limited: false,
                protocols: vec![],
                namespaces: serde_json::json!({}),
                created_ts: 0,
                updated_ts: None,
                description: None,
                api_key: None,
                config: serde_json::json!({}),
            },
            ApplicationService {
                id: 3,
                as_id: "gamma".to_string(),
                url: Some("http://localhost".to_string()),
                as_token: "a".to_string(),
                hs_token: "b".to_string(),
                sender_localpart: "@gamma:example.com".to_string(),
                is_enabled: true,
                is_rate_limited: false,
                protocols: vec![],
                namespaces: serde_json::json!({}),
                created_ts: 0,
                updated_ts: None,
                description: None,
                api_key: None,
                config: serde_json::json!({}),
            },
            ApplicationService {
                id: 4,
                as_id: "delta".to_string(),
                url: Some("http://localhost".to_string()),
                as_token: "a".to_string(),
                hs_token: "b".to_string(),
                sender_localpart: "@delta:example.com".to_string(),
                is_enabled: true,
                is_rate_limited: false,
                protocols: vec![],
                namespaces: serde_json::json!({}),
                created_ts: 0,
                updated_ts: None,
                description: None,
                api_key: None,
                config: serde_json::json!({}),
            },
        ];
        let statistics = vec![
            serde_json::json!({
                "as_id": "alpha",
                "pending_transaction_count": 1,
                "pending_event_count": 5
            }),
            serde_json::json!({
                "as_id": "beta",
                "pending_transaction_count": 1,
                "pending_event_count": 1
            }),
            serde_json::json!({
                "as_id": "gamma",
                "pending_transaction_count": 0,
                "pending_event_count": 4
            }),
            serde_json::json!({
                "as_id": "delta",
                "pending_transaction_count": 0,
                "pending_event_count": 2
            }),
        ];

        let rotated = controller.plan_dispatch_order(&services, &statistics, 1);
        let priorities: Vec<_> = rotated.iter().map(|candidate| candidate.priority).collect();
        assert_eq!(
            priorities,
            vec![
                DispatchPriority::PendingTransaction,
                DispatchPriority::PendingTransaction,
                DispatchPriority::PendingEvents,
                DispatchPriority::PendingEvents,
            ]
        );
        assert_eq!(
            rotated.iter().map(|candidate| candidate.as_id.as_str()).collect::<Vec<_>>(),
            vec!["beta", "alpha", "delta", "gamma"]
        );
    }
}
