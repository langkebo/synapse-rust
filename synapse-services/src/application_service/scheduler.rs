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

pub(crate) const SCHEDULER_STATE_LAST_TICK_TS: &str = "scheduler_last_tick_ts";
pub(crate) const SCHEDULER_STATE_LAST_RESULT: &str = "scheduler_last_result";
pub(crate) const SCHEDULER_STATE_PENDING_EVENT_COUNT: &str = "scheduler_pending_event_count";
pub(crate) const SCHEDULER_STATE_PENDING_TRANSACTION_COUNT: &str = "scheduler_pending_transaction_count";
pub(crate) const SCHEDULER_STATE_BACKLOG_STATE: &str = "scheduler_backlog_state";
pub(crate) const SCHEDULER_STATE_TRANSACTION_STATE: &str = "scheduler_transaction_state";
pub(crate) const SCHEDULER_STATE_LAST_DISPATCHED_EVENTS: &str = "scheduler_last_dispatched_events";
pub(crate) const SCHEDULER_STATE_LAST_ELAPSED_MS: &str = "scheduler_last_elapsed_ms";
pub(crate) const SCHEDULER_STATE_TOTAL_SUCCESS_COUNT: &str = "scheduler_total_success_count";
pub(crate) const SCHEDULER_STATE_TOTAL_FAILURE_COUNT: &str = "scheduler_total_failure_count";
pub(crate) const SCHEDULER_STATE_TOTAL_BACKOFF_COUNT: &str = "scheduler_total_backoff_count";
pub(crate) const SCHEDULER_STATE_TOTAL_CAPACITY_LIMITED_COUNT: &str = "scheduler_total_capacity_limited_count";
pub(crate) const SCHEDULER_STATE_TOTAL_IN_FLIGHT_COUNT: &str = "scheduler_total_in_flight_count";
/// Persisted per-AS consecutive failure count, so a restart resumes the
/// disable-after-N countdown instead of silently zeroing it.
pub(crate) const SCHEDULER_STATE_CONSECUTIVE_FAILURES: &str = "scheduler_consecutive_failures";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DispatchPriority {
    PendingTransaction,
    PendingEvents,
}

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

use policy::*;

mod construct;
mod failure;
mod policy;
mod tick;

#[cfg(test)]
mod tests;
