use super::*;

/// 构造 `id` / `as_id` 唯一、其余字段固定的 `ApplicationService` 测试替身。
fn app_service(id: i64, as_id: &str) -> ApplicationService {
    ApplicationService {
        id,
        as_id: as_id.to_string(),
        url: Some("http://localhost".to_string()),
        as_token: "a".to_string(),
        hs_token: "b".to_string(),
        sender_localpart: format!("@{as_id}:example.com"),
        is_enabled: true,
        is_rate_limited: false,
        protocols: vec![],
        namespaces: serde_json::json!({}),
        created_ts: 0,
        updated_ts: None,
        description: None,
        api_key: None,
        config: serde_json::json!({}),
    }
}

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

/// AS-RECOVER-01（上游 #20458：*appservices could stay down indefinitely if a failed
/// send had already started a recoverer for one of them before the scheduler started*）。
///
/// 本仓**构造不出**上游那个时序：恢复器不是独立任务/对象，而是调度器上的
/// `recoverers: Mutex<HashMap<String, Recoverer>>` 字段（`scheduler.rs:125`，初值见
/// `scheduler/construct.rs:69`），唯一写入口是调度器自己的 tick
/// （`scheduler/tick.rs:135` 的 `Err` 分支）。调度器实例不存在时，恢复器也不存在；
/// 也不存在上游那种「已激活/已排程」布尔位——`is_recoverer_ready`（`scheduler/failure.rs:167`）
/// 每 tick 只比较时间，所以哪怕失败记录写在 `start()` 之前，窗口一过也一定被重新调度。
///
/// 这里钉住可观测的那一半不变量：退避封顶、窗口过后无条件就绪、成功后回到初始值。
#[test]
fn test_recoverer_state_cannot_park_appservice_forever() {
    let mut r = Recoverer::new();
    // 大量失败把退避推满：上限必须有界，否则「重启前的连续失败」会推成天文数字。
    for _ in 0..100 {
        r.record_failure();
    }
    assert_eq!(
        r.backoff,
        Duration::from_millis(RECOVERY_MAX_BACKOFF_MS),
        "退避必须封顶在 RECOVERY_MAX_BACKOFF_MS，否则 AS 的停机时间不可界"
    );

    // 刚失败完：本 tick 不派发。
    assert!(!r.is_ready(), "退避窗口内不应重试");

    // 关键断言：`is_ready` 只看时间，没有任何需要外部事件来「解封」的粘滞状态，
    // 所以最迟 RECOVERY_MAX_BACKOFF_MS 之后必然重新参与调度。
    r.last_failure = Instant::now() - Duration::from_millis(RECOVERY_MAX_BACKOFF_MS + 1);
    assert!(r.is_ready(), "退避窗口过后必须无条件就绪：不存在「恢复器已激活 ⇒ 永不再调度」的状态");

    // 成功一次即回到初始退避，证明状态可再生、不残留。
    r.record_success();
    assert_eq!(r.backoff, Duration::from_millis(RECOVERY_INITIAL_BACKOFF_MS));
    assert!(r.is_ready());
}

#[test]
fn test_transaction_controller_prioritizes_pending_transactions() {
    let controller = TransactionController;
    let services = vec![app_service(1, "alpha"), app_service(2, "beta")];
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
    let services = vec![app_service(1, "alpha"), app_service(2, "beta")];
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
    let services =
        vec![app_service(1, "alpha"), app_service(2, "beta"), app_service(3, "gamma"), app_service(4, "delta")];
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
