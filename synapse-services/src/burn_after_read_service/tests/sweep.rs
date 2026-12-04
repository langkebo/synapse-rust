//! Sweep failure path: retry counter and dead-letter parking.

use synapse_common::{ApiError, ApiResult};

use super::*;

fn pending_row(id: i64, retry_count: i32) -> BurnPendingRow {
    BurnPendingRow {
        id,
        user_id: format!("@u{id}:ex.com"),
        room_id: "!room:ex.com".into(),
        event_id: format!("$event{id}:ex.com"),
        created_ts: 0,
        delete_ts: 0,
        is_processed: false,
        retry_count,
        last_error: None,
        is_dead_letter: false,
    }
}

#[tokio::test]
async fn process_expired_burns_log_failure_increments_retry_count() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(1, 0)]));
    store.state.lock().expect("mutex poisoned").fail_log_burned = true;
    let svc = make_service(store.clone());

    svc.process_expired_burns().await.unwrap();

    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(s.increment_retry_count_calls.len(), 1, "failed log must bump the retry counter");
    assert_eq!(s.increment_retry_count_calls[0].0, vec![1]);
    assert!(
        s.increment_retry_count_calls[0].1.contains("log_burned_event_batch"),
        "last_error must carry the underlying failure, got {:?}",
        s.increment_retry_count_calls[0].1
    );
    assert!(s.mark_processed_calls.is_empty(), "a failed log must not mark the row processed");
    assert!(s.mark_dead_letter_calls.is_empty(), "one failure is far from the retry budget");
}

#[tokio::test]
async fn process_expired_burns_mark_failure_increments_retry_count() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(2, 0)]));
    store.state.lock().expect("mutex poisoned").fail_mark_processed = true;
    let svc = make_service(store.clone());

    svc.process_expired_burns().await.unwrap();

    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(s.log_burned_calls.len(), 1, "the idempotent audit log is written before the mark");
    assert_eq!(s.increment_retry_count_calls.len(), 1, "failed mark must bump the retry counter");
    assert_eq!(s.increment_retry_count_calls[0].0, vec![2]);
    assert!(s.increment_retry_count_calls[0].1.contains("mark_burn_processed_batch"));
    assert!(s.mark_dead_letter_calls.is_empty());
}

#[tokio::test]
async fn transient_finalize_failure_never_dead_letters_even_at_retry_budget() {
    // P1-3：finalize 因 DB 抖动失败时，即便 retry_count 早已超过旧预算，
    // 也只能累加观测计数，不能把行转 dead-letter（否则短暂故障即永久漏删）。
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(3, 100), pending_row(4, 0)]));
    store.state.lock().expect("mutex poisoned").fail_log_burned = true;
    let svc = make_service(store.clone());

    svc.process_expired_burns().await.unwrap();

    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(s.increment_retry_count_calls.len(), 1);
    assert_eq!(s.increment_retry_count_calls[0].0, vec![3, 4], "every row in the failed batch is observed");
    assert!(s.mark_dead_letter_calls.is_empty(), "transient DB errors must not dead-letter rows (P1-3)");
    assert!(s.expired_burns.iter().all(|r| !r.is_dead_letter));
}

#[tokio::test]
async fn missing_author_is_dead_lettered_and_skipped_by_later_sweeps() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(5, 0)]));
    // 登记表与事件图都取不到作者 → 只有这种情况才允许转 dead-letter。
    let svc = make_service_missing_author(store.clone());

    svc.process_expired_burns().await.unwrap();

    {
        let s = store.state.lock().expect("mutex poisoned");
        assert_eq!(s.mark_dead_letter_calls, vec![vec![5]], "an unresolvable author parks the row");
        assert!(s.log_burned_calls.is_empty(), "dead-letter rows must not be logged as burned (P1-6)");
        assert!(s.mark_processed_calls.is_empty());
    }

    // get_expired_burns 会过滤 dead-letter 行，下一轮 sweep 不会再碰它。
    let recovered = svc.process_expired_burns().await.unwrap();
    assert!(recovered.is_empty(), "dead-lettered rows must not be retried");

    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(s.increment_retry_count_calls.len(), 0, "dead-letter is final, not a retry");
}

/// B31：读事件是瞬时故障，不能当成「作者缺失」转 dead-letter——
/// 行必须保持未处理并记录退避，下一轮还能再扫到。
#[tokio::test]
async fn transient_event_read_failure_keeps_the_row_for_retry() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(9, 0)]));
    let svc = make_service_failing_reader(store.clone());

    svc.process_expired_burns().await.unwrap();

    let s = store.state.lock().expect("mutex poisoned");
    assert!(
        s.mark_dead_letter_calls.iter().all(Vec::is_empty),
        "a transient read failure must not dead-letter the row"
    );
    assert!(s.mark_processed_calls.is_empty(), "the row must stay unprocessed so a later sweep retries it");
    assert_eq!(s.increment_retry_count_calls.len(), 1, "the transient failure is recorded with backoff");
    assert_eq!(s.increment_retry_count_calls[0].0, vec![9]);
    assert!(s.increment_retry_count_calls[0].1.contains("injected event read failure"));
    assert!(s.expired_burns.iter().all(|r| !r.is_dead_letter));
}

/// B15：房间失格时 sweep 必须取消任务，而不是继续入队焚毁。
struct IneligibleRoom;

#[async_trait::async_trait]
impl BurnEligibilitySource for IneligibleRoom {
    async fn gather(&self, _room_id: &str, _user_id: &str) -> ApiResult<BurnRoomFacts> {
        Err(ApiError::forbidden("burn_after_read_requires_mutual_friend".to_string()))
    }

    // 读者仍在房间，失格原因是 gather 返回的 403（例如好友关系失效）。
    async fn is_joined(&self, _room_id: &str, _user_id: &str) -> ApiResult<bool> {
        Ok(true)
    }
}

#[tokio::test]
async fn ineligible_room_cancels_burn_without_enqueueing() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(6, 0)]));
    let svc = Arc::new(
        BurnAfterReadService::new(store.clone())
            .with_eligibility(Arc::new(IneligibleRoom))
            .with_event_reader(Arc::new(AllowAllEventReader)),
    );

    svc.process_expired_burns().await.unwrap();

    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(
        s.burn_event_states,
        vec![("$event6:ex.com".to_string(), "cancelled".to_string())],
        "an ineligible room must mark the burn cancelled"
    );
    assert!(s.redaction_jobs.is_empty(), "ineligible rooms must not enqueue a redaction job");
    assert_eq!(s.mark_processed_calls, vec![6], "the cancelled row must not be rescanned forever");
    assert!(s.log_burned_calls.is_empty(), "a cancelled burn is not a completed burn");
    assert!(s.mark_dead_letter_calls.iter().all(Vec::is_empty), "cancellation is not a dead letter");
    // B30：老数据没有 `burn_events` 登记行时，取消前必须先补登记，
    // 否则 `set_burn_event_state` 影响 0 行却返回 Ok，终态静默丢失。
    assert_eq!(
        s.register_burn_event_calls,
        vec![("$event6:ex.com".to_string(), "!room:ex.com".to_string(), "@bob:ex.com".to_string(), MIN_BURN_AFTER_MS,)],
        "a row without a registry entry must be backfilled before cancellation"
    );
}

/// B30：登记行已存在时不应重复补登记，但仍要写入 `cancelled` 终态。
#[tokio::test]
async fn cancel_does_not_backfill_an_existing_registry_row() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(8, 0)]));
    store
        .state
        .lock()
        .expect("mutex poisoned")
        .burn_event_senders
        .insert("$event8:ex.com".into(), "@bob:ex.com".into());
    let svc = Arc::new(
        BurnAfterReadService::new(store.clone())
            .with_eligibility(Arc::new(IneligibleRoom))
            .with_event_reader(Arc::new(AllowAllEventReader)),
    );

    svc.process_expired_burns().await.unwrap();

    let s = store.state.lock().expect("mutex poisoned");
    assert!(s.register_burn_event_calls.is_empty(), "an already-registered row must not be re-registered");
    assert_eq!(
        s.burn_event_states,
        vec![("$event8:ex.com".to_string(), "cancelled".to_string())],
        "the existing registry row still gets the cancelled terminal state"
    );
    assert_eq!(s.mark_processed_calls, vec![8]);
}

/// B30：取消状态没落库就不能把行标成 processed，否则客户端既看不到
/// `cancelled`，也不会再收到这条行，本地副本只能等 `delete_ts`。
#[tokio::test]
async fn cancellation_state_failure_keeps_the_row_for_retry() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(7, 0)]));
    store.state.lock().expect("mutex poisoned").fail_set_burn_event_state = true;
    let svc = Arc::new(
        BurnAfterReadService::new(store.clone())
            .with_eligibility(Arc::new(IneligibleRoom))
            .with_event_reader(Arc::new(AllowAllEventReader)),
    );

    svc.process_expired_burns().await.unwrap();

    let s = store.state.lock().expect("mutex poisoned");
    assert!(s.burn_event_states.is_empty(), "the state write was injected to fail");
    assert!(
        s.mark_processed_calls.is_empty(),
        "the row must stay unprocessed so the next sweep can persist the cancellation"
    );
    assert!(s.redaction_jobs.is_empty(), "an ineligible room must not enqueue a redaction job");
    // B37：写 `cancelled` 失败是瞬时错误，必须计入重试退避，否则每轮都重扫这一行。
    assert_eq!(s.increment_retry_count_calls.len(), 1, "the failed state write must bump the retry counter");
    assert_eq!(s.increment_retry_count_calls[0].0, vec![7]);
    assert!(
        s.increment_retry_count_calls[0].1.contains("set_burn_event_state(cancelled)"),
        "last_error must name the failed state write, got {:?}",
        s.increment_retry_count_calls[0].1
    );
}

/// B37：准入复核返回瞬时错误（非 403）时必须保留该行并退避——状态库持续
/// 异常时，不能每轮都重扫同一行、刷满日志。
struct TransientEligibility;

#[async_trait::async_trait]
impl BurnEligibilitySource for TransientEligibility {
    async fn gather(&self, _room_id: &str, _user_id: &str) -> ApiResult<BurnRoomFacts> {
        Err(ApiError::internal("injected eligibility outage"))
    }

    async fn is_joined(&self, _room_id: &str, _user_id: &str) -> ApiResult<bool> {
        Ok(true)
    }
}

#[tokio::test]
async fn transient_eligibility_failure_backs_off_instead_of_rescanning() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(10, 0)]));
    let svc = Arc::new(
        BurnAfterReadService::new(store.clone())
            .with_eligibility(Arc::new(TransientEligibility))
            .with_event_reader(Arc::new(AllowAllEventReader)),
    );

    svc.process_expired_burns().await.unwrap();

    let s = store.state.lock().expect("mutex poisoned");
    assert!(s.mark_processed_calls.is_empty(), "a transient eligibility error must not finalize the row");
    assert!(s.redaction_jobs.is_empty(), "no redaction job may be enqueued while eligibility is unknown");
    assert!(
        s.burn_event_states.is_empty(),
        "a transient failure must not be mistaken for `cancelled` (only 403 cancels)"
    );
    assert_eq!(s.increment_retry_count_calls.len(), 1, "the transient failure is recorded with backoff");
    assert_eq!(s.increment_retry_count_calls[0].0, vec![10]);
    assert!(
        s.increment_retry_count_calls[0].1.contains("eligibility re-check failed"),
        "last_error must name the eligibility re-check, got {:?}",
        s.increment_retry_count_calls[0].1
    );
}

// ── B26：sweep 在单 tick 内连续取批追赶，并受批数上限约束 ──

fn pipeline_with_config(
    store: Arc<FakeBurnStore>,
    sweep_batch: i64,
    sweep_max_rounds: u32,
) -> Arc<BurnAfterReadService> {
    let config = BurnRolloutConfig { sweep_batch, sweep_max_rounds, ..Default::default() };
    Arc::new(
        BurnAfterReadService::new(store)
            .with_eligibility(Arc::new(AllowAllEligibility))
            .with_event_reader(Arc::new(AllowAllEventReader))
            .with_rollout_config(config),
    )
}

#[tokio::test]
async fn sweep_stops_after_a_partial_batch() {
    let store =
        Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(11, 0), pending_row(12, 0), pending_row(13, 0)]));
    let svc = pipeline_with_config(store.clone(), 10, 5);
    let pipeline = BurnRedactionPipeline::new(svc);

    let processed = pipeline.sweep_expired().await.unwrap();

    assert_eq!(processed, 3, "a partial batch must be the last round");
    assert_eq!(store.state.lock().expect("mutex poisoned").mark_processed_calls.len(), 3);
}

#[tokio::test]
async fn sweep_drains_full_batches_until_the_round_cap() {
    // 存储层每轮都返回满批（fake 不消费行），因此只有批数上限能让循环停下；
    // 断言 3 轮 × 每轮 2 行，证明「满批 → 继续取批」与上限同时生效。
    let rows: Vec<BurnPendingRow> = (21..=24).map(|id| pending_row(id, 0)).collect();
    let store = Arc::new(FakeBurnStore::with_expired_burns(rows));
    let svc = pipeline_with_config(store.clone(), 2, 3);
    let pipeline = BurnRedactionPipeline::new(svc);

    let processed = pipeline.sweep_expired().await.unwrap();

    assert_eq!(processed, 6, "three capped rounds of two rows each");
    assert_eq!(store.state.lock().expect("mutex poisoned").mark_processed_calls.len(), 6);
}

// ── B31：管理端手动重放死信行 ──

#[tokio::test]
async fn replay_dead_letter_burns_forwards_the_limit_and_returns_the_count() {
    let store = Arc::new(FakeBurnStore::new());
    store.state.lock().expect("mutex poisoned").requeue_dead_letter_result = 7;
    let svc = make_service(store.clone());

    let before = synapse_common::current_timestamp_millis();
    let replayed = svc.replay_dead_letter_burns(50).await.unwrap();
    let after = synapse_common::current_timestamp_millis();

    assert_eq!(replayed, 7, "the service returns the storage count verbatim");
    let calls = store.state.lock().expect("mutex poisoned").requeue_dead_letter_calls.clone();
    assert_eq!(calls.len(), 1, "one admin call maps to exactly one storage requeue");
    let (now_ms, limit) = calls[0];
    assert_eq!(limit, 50, "the caller's limit is forwarded unchanged");
    assert!((before..=after).contains(&now_ms), "the requeue timestamp is taken at call time, got {now_ms}");
}

#[tokio::test]
async fn replay_dead_letter_burns_clamps_a_non_positive_limit_to_one() {
    let store = Arc::new(FakeBurnStore::new());
    let svc = make_service(store.clone());

    let _ = svc.replay_dead_letter_burns(0).await.unwrap();
    let _ = svc.replay_dead_letter_burns(-5).await.unwrap();

    let limits: Vec<i64> =
        store.state.lock().expect("mutex poisoned").requeue_dead_letter_calls.iter().map(|(_, l)| *l).collect();
    assert_eq!(limits, vec![1, 1], "a non-positive limit must not turn into an unbounded UPDATE");
}

// ── B36：管理端可见的死信列表与媒体死信重放 ──

#[tokio::test]
async fn list_dead_letter_burns_only_returns_unprocessed_dead_letters() {
    let store =
        Arc::new(FakeBurnStore::with_pending_burns(vec![pending_row(1, 3), pending_row(2, 0), pending_row(3, 5)]));
    {
        let mut s = store.state.lock().expect("mutex poisoned");
        s.pending_burns[0].is_dead_letter = true;
        s.pending_burns[2].is_dead_letter = true;
        s.pending_burns[2].is_processed = true;
    }
    let svc = make_service(store.clone());

    let rows = svc.list_dead_letter_burns(100, None, None, None, None).await.unwrap();

    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![1], "only unprocessed dead-letter rows are visible to operators");
}

#[tokio::test]
async fn list_dead_letter_media_includes_room_and_registration_time() {
    let store = Arc::new(FakeBurnStore::new());
    {
        let mut s = store.state.lock().expect("mutex poisoned");
        s.dead_letter_media = vec!["$m1:ex.com".into(), "$m2:ex.com".into(), "$gone:ex.com".into()];
        for (event_id, room_id, created_at) in
            [("$m1:ex.com", "!a:ex.com", 1_700_000_000_000_i64), ("$m2:ex.com", "!b:ex.com", 1_700_000_001_000)]
        {
            s.burn_event_records.insert(
                event_id.into(),
                BurnEventRegistryRow {
                    event_id: event_id.into(),
                    room_id: room_id.into(),
                    sender: "@u:ex.com".into(),
                    ttl_ms: 60_000,
                    state: "media_purge_failed".into(),
                    created_at,
                },
            );
        }
    }
    let svc = make_service(store.clone());

    let (media, skipped) = svc.list_dead_letter_media(10, None, None, None, None).await.unwrap();
    assert_eq!(skipped, 1, "R4：登记行已被并发清理的死信必须计入 skipped");

    assert_eq!(
        media,
        vec![
            BurnMediaDeadLetter {
                event_id: "$m1:ex.com".into(),
                room_id: "!a:ex.com".into(),
                user_id: "@u:ex.com".into(),
                created_at: 1_700_000_000_000,
            },
            BurnMediaDeadLetter {
                event_id: "$m2:ex.com".into(),
                room_id: "!b:ex.com".into(),
                user_id: "@u:ex.com".into(),
                created_at: 1_700_000_001_000,
            },
        ],
        "B40：媒体死信必须带房间与登记时间；登记行已被并发清理的死信应跳过"
    );
}

#[tokio::test]
async fn replay_dead_letter_media_returns_the_storage_count_and_clamps_the_limit() {
    let store = Arc::new(FakeBurnStore::new());
    store.state.lock().expect("mutex poisoned").requeue_dead_letter_media_result = 4;
    let svc = make_service(store.clone());

    let replayed = svc.replay_dead_letter_media(25).await.unwrap();
    assert_eq!(replayed, 4, "the service returns the storage count verbatim");

    let _ = svc.replay_dead_letter_media(0).await.unwrap();
    let limits = store.state.lock().expect("mutex poisoned").requeue_dead_letter_media_calls.clone();
    assert_eq!(limits, vec![25, 1], "a non-positive limit must not turn into an unbounded UPDATE");
}
