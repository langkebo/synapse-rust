//! Sweep failure path: retry counter and dead-letter parking.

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
async fn process_expired_burns_dead_letters_row_after_max_retries() {
    // Seed one row right at the budget edge and one with room to spare.
    let store =
        Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(3, BURN_MAX_RETRY - 1), pending_row(4, 0)]));
    store.state.lock().expect("mutex poisoned").fail_log_burned = true;
    let svc = make_service(store.clone());

    svc.process_expired_burns().await.unwrap();

    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(s.increment_retry_count_calls.len(), 1);
    assert_eq!(s.increment_retry_count_calls[0].0, vec![3, 4], "every row in the batch is counted");
    assert_eq!(s.mark_dead_letter_calls, vec![vec![3]], "only the exhausted row is parked");
    let dead: Vec<i64> = s.expired_burns.iter().filter(|r| r.is_dead_letter).map(|r| r.id).collect();
    assert_eq!(dead, vec![3]);
}

#[tokio::test]
async fn dead_lettered_rows_are_skipped_by_later_sweeps() {
    let store = Arc::new(FakeBurnStore::with_expired_burns(vec![pending_row(5, BURN_MAX_RETRY - 1)]));
    store.state.lock().expect("mutex poisoned").fail_log_burned = true;
    let svc = make_service(store.clone());

    svc.process_expired_burns().await.unwrap();
    // Second sweep sees a dead lettered row: get_expired_burns filters it out.
    let recovered = svc.process_expired_burns().await.unwrap();
    assert!(recovered.is_empty(), "dead-lettered rows must not be retried");

    let s = store.state.lock().expect("mutex poisoned");
    assert_eq!(s.increment_retry_count_calls.len(), 1, "the second sweep must not touch the dead letter");
}
