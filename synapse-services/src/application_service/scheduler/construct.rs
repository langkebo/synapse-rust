//! 构造与运行入口：`new` / 容量选项 / `start` / `run_once`。

use super::*;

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
}
