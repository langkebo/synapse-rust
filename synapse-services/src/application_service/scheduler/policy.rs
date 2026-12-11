//! 调度策略：退避态、积压/事务状态判定、候选排序与轮转、失败恢复器。

use super::*;

pub(super) struct DispatchCandidate {
    pub(super) as_id: String,
    pub(super) priority: DispatchPriority,
    pub(super) pending_transaction_count: i64,
    pub(super) pending_event_count: i64,
    pub(super) has_statistics: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SchedulerResult {
    Dispatched,
    Idle,
    Backoff,
    CapacityLimited,
    InFlight,
    Failed,
}

impl SchedulerResult {
    pub(super) fn as_str(self) -> &'static str {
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
pub(super) enum TransactionState {
    Idle,
    PendingEvents,
    PendingTransaction,
    RetryBackoff,
    InFlight,
    CapacityLimited,
}

impl TransactionState {
    pub(super) fn as_str(self) -> &'static str {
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
pub(super) struct TransactionController;

impl TransactionController {
    pub(super) fn sort_candidates(candidates: &mut [DispatchCandidate], start_offset: usize) {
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

    pub(super) fn plan_dispatch_order(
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
pub(super) struct Recoverer {
    /// When the last failure occurred (system monotonic time).
    pub(super) last_failure: Instant,
    /// Current backoff duration, doubles on each consecutive failure.
    pub(super) backoff: Duration,
    /// Maximum backoff cap.
    pub(super) max_backoff: Duration,
}

impl Recoverer {
    pub(super) fn new() -> Self {
        Self {
            last_failure: Instant::now(),
            backoff: Duration::from_millis(RECOVERY_INITIAL_BACKOFF_MS),
            max_backoff: Duration::from_millis(RECOVERY_MAX_BACKOFF_MS),
        }
    }

    /// Record a failure and increase the backoff (exponential, capped).
    pub(super) fn record_failure(&mut self) {
        self.last_failure = Instant::now();
        self.backoff = (self.backoff * 2).min(self.max_backoff);
    }

    /// Record a successful delivery — reset backoff to initial.
    pub(super) fn record_success(&mut self) {
        self.backoff = Duration::from_millis(RECOVERY_INITIAL_BACKOFF_MS);
    }

    /// Returns `true` when enough time has elapsed since the last failure
    /// to warrant another delivery attempt.
    pub(super) fn is_ready(&self) -> bool {
        self.last_failure.elapsed() >= self.backoff
    }
}
