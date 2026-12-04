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
}
