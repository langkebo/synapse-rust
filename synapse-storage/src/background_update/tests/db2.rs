use super::*;

#[tokio::test]
async fn test_db_acquire_lock_with_retry_success() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);

    // No existing lock → should succeed on first attempt
    let acquired = storage
        .acquire_lock_with_retry("lock_retry_1", "worker_1", 60_000, 3, 100)
        .await
        .expect("Failed to acquire lock with retry");
    assert!(acquired);
}

#[tokio::test]
async fn test_db_acquire_lock_with_retry_exhausted() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);

    // Pre-acquire the lock with a long duration
    storage.acquire_lock("lock_retry_2", "holder", 300_000).await.expect("Failed to pre-acquire lock");

    // Retry should exhaust all attempts and return false
    let acquired = storage
        .acquire_lock_with_retry("lock_retry_2", "worker_2", 60_000, 2, 10)
        .await
        .expect("Failed to acquire lock with retry");
    assert!(!acquired);
}

#[tokio::test]
async fn test_db_release_and_is_locked() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);

    storage.acquire_lock("lock_4", "worker_1", 60_000).await.expect("Failed to acquire lock");
    assert!(storage.is_locked("lock_4").await.expect("Failed to check lock"));

    storage.release_lock("lock_4").await.expect("Failed to release lock");
    assert!(!storage.is_locked("lock_4").await.expect("Failed to check lock"));

    // Releasing non-existent lock should not error
    storage.release_lock("nonexistent").await.expect("Releasing nonexistent should not error");
}

#[tokio::test]
async fn test_db_is_locked_expired() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);

    // Acquire with very short duration
    storage.acquire_lock("lock_5", "worker_1", 1).await.expect("Failed to acquire lock");

    // Expire it deterministically rather than racing a 50ms window.
    expire_lock(&pool, "lock_5").await;

    // Expired lock should not be considered locked
    let is_locked = storage.is_locked("lock_5").await.expect("Failed to check lock");
    assert!(!is_locked);
}

#[tokio::test]
async fn test_db_cleanup_expired_locks() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);

    // Acquire an expired lock (duration 1ms)
    storage.acquire_lock("expired_lock", "worker", 1).await.expect("Failed to acquire lock");
    // Acquire an active lock
    storage.acquire_lock("active_lock", "worker", 300_000).await.expect("Failed to acquire lock");

    // Wait for the first to expire
    // Expire only the 1ms lock; `active_lock` must survive the sweep.
    expire_lock(&pool, "expired_lock").await;

    let deleted = storage.cleanup_expired_locks().await.expect("Failed to cleanup expired locks");
    assert_eq!(deleted, 1);

    // Active lock should still be locked
    assert!(storage.is_locked("active_lock").await.expect("Failed to check lock"));
    assert!(!storage.is_locked("expired_lock").await.expect("Failed to check lock"));
}

#[tokio::test]
async fn test_db_add_and_get_history() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);

    let h1 = storage.add_history("hist_job", "completed", 100, None, None).await.expect("Failed to add history 1");
    assert_eq!(h1.job_name, "hist_job");
    assert_eq!(h1.status, "completed");
    assert_eq!(h1.items_processed, 100);

    let h2 = storage
        .add_history("hist_job", "failed", 50, Some("connection error"), Some(serde_json::json!({"retry": 3})))
        .await
        .expect("Failed to add history 2");
    assert_eq!(h2.status, "failed");
    assert_eq!(h2.error_message.as_deref(), Some("connection error"));

    let history = storage.get_history("hist_job", 10).await.expect("Failed to get history");
    assert_eq!(history.len(), 2);
    // ORDER BY execution_start_ts DESC — most recent first
    assert_eq!(history[0].status, "failed");
    assert_eq!(history[1].status, "completed");

    // Test limit
    let limited = storage.get_history("hist_job", 1).await.expect("Failed to get limited history");
    assert_eq!(limited.len(), 1);

    // Empty history for non-existent job
    let empty = storage.get_history("nonexistent", 10).await.expect("Failed to get empty history");
    assert!(empty.is_empty());
}

#[tokio::test]
async fn test_db_retry_failed() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();

    // Failed with retry_count 0, max_retries 3 → should be retried
    insert_update_row(&pool, "retryable_job", "failed", now, 100, 50, 0, 3).await;
    // Failed with retry_count 3, max_retries 3 → should NOT be retried
    insert_update_row(&pool, "exhausted_job", "failed", now, 100, 50, 3, 3).await;

    let count = storage.retry_failed().await.expect("Failed to retry failed updates");
    assert_eq!(count, 1);

    // Verify retryable_job is now pending with retry_count = 1
    let retried = storage.get_update("retryable_job").await.expect("Failed to get update").unwrap();
    assert_eq!(retried.status, "pending");
    assert_eq!(retried.retry_count, 1);
    assert!(retried.error_message.is_none());

    // Verify exhausted_job is still failed
    let exhausted = storage.get_update("exhausted_job").await.expect("Failed to get update").unwrap();
    assert_eq!(exhausted.status, "failed");
    assert_eq!(exhausted.retry_count, 3);
}

#[tokio::test]
async fn test_db_count_by_status_and_all() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();

    insert_update_row(&pool, "p1", "pending", now, 100, 0, 0, 3).await;
    insert_update_row(&pool, "p2", "pending", now, 100, 0, 0, 3).await;
    insert_update_row(&pool, "r1", "running", now, 100, 50, 0, 3).await;

    let pending_count = storage.count_by_status("pending").await.expect("Failed to count pending");
    assert_eq!(pending_count, 2);

    let running_count = storage.count_by_status("running").await.expect("Failed to count running");
    assert_eq!(running_count, 1);

    let total = storage.count_all().await.expect("Failed to count all");
    assert_eq!(total, 3);

    let completed_count = storage.count_by_status("completed").await.expect("Failed to count completed");
    assert_eq!(completed_count, 0);
}

#[tokio::test]
async fn test_db_get_stats_empty() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let stats = storage.get_stats(10).await.expect("Failed to get stats");
    assert!(stats.is_empty());
}

#[tokio::test]
async fn test_db_get_stats_with_data() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();

    sqlx::query(
        r#"INSERT INTO background_update_stats (
            job_name, total_updates, completed_updates, failed_updates,
            last_run_ts, next_run_ts, average_duration_ms, created_ts, updated_ts
        ) VALUES ($1, 10, 8, 2, $2, $3, 5000, $2, $2)"#,
    )
    .bind("stats_job")
    .bind(now)
    .bind(now + 3_600_000)
    .execute(pool.as_ref())
    .await
    .expect("Failed to insert stats row");

    let stats = storage.get_stats(10).await.expect("Failed to get stats");
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].job_name, "stats_job");
    assert_eq!(stats[0].total_updates, 10);
    assert_eq!(stats[0].completed_updates, 8);
    assert_eq!(stats[0].failed_updates, 2);
}

#[tokio::test]
async fn test_db_store_api_trait_impl() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let suffix = bu_unique_suffix();

    // Test trait method create_update
    let request = CreateBackgroundUpdateRequest {
        job_name: format!("trait_job_{suffix}"),
        job_type: "test".to_string(),
        description: None,
        table_name: None,
        column_name: None,
        total_items: Some(100),
        batch_size: None,
        sleep_ms: None,
        depends_on: None,
        metadata: None,
    };
    let update = BackgroundUpdateStoreApi::create_update(&storage, request).await.expect("trait create_update failed");
    assert_eq!(update.status, "pending");

    // Test trait method count_all
    let total = BackgroundUpdateStoreApi::count_all(&storage).await.expect("trait count_all failed");
    assert!(total >= 1);

    // Test trait method delete_update — `create_update` writes `update_name` itself,
    // so delete locates the row without any test-side repair (D-31).
    assert!(
        BackgroundUpdateStoreApi::delete_update(&storage, &format!("trait_job_{suffix}"))
            .await
            .expect("trait delete_update failed"),
        "trait delete_update must report the row it removed"
    );

    let after = BackgroundUpdateStoreApi::get_update(&storage, &format!("trait_job_{suffix}"))
        .await
        .expect("trait get_update failed");
    assert!(after.is_none());
}

/// Regression test for D-31: `create_update` omitted the NOT NULL `update_name`
/// column, so every insert failed with 23502 on the migrated schema while the
/// hand-rolled toy table made the same call succeed in tests.
#[tokio::test]
async fn test_create_update_roundtrip() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };

    let storage = BackgroundUpdateStorage::new(&pool);
    let suffix = bu_unique_suffix();
    let job_name = format!("roundtrip_{suffix}");
    let request = CreateBackgroundUpdateRequest {
        job_name: job_name.clone(),
        job_type: "migration".to_string(),
        description: None,
        table_name: None,
        column_name: None,
        total_items: None,
        batch_size: None,
        sleep_ms: None,
        depends_on: None,
        metadata: None,
    };

    let created = storage.create_update(request.clone()).await.expect("create_update must succeed");
    assert_eq!(created.job_name, job_name, "create_update must return the row it just wrote");

    // The row must be addressable by `update_name`, which is the column every
    // other statement in this module filters on.
    let fetched = storage.get_update(&job_name).await.expect("get_update must succeed");
    let fetched = fetched.expect("get_update must find the row created by create_update");
    assert_eq!(fetched.job_name, job_name);

    // Repeated create must hit `uq_background_updates_name` (23505), not silently
    // write a second row — the toy schema had no UNIQUE constraint, so this was
    // unobservable before.
    let duplicate_error = storage.create_update(request).await.expect_err("duplicate update_name must be rejected");
    let duplicate_code = match &duplicate_error {
        sqlx::Error::Database(db) => db.code().map(|code| code.to_string()),
        _ => None,
    };
    assert_eq!(
        duplicate_code.as_deref(),
        Some("23505"),
        "expected a unique-constraint violation, got {duplicate_error}"
    );

    assert!(
        storage.delete_update(&job_name).await.expect("delete_update must succeed"),
        "deleting an existing row must report true"
    );
    let after_delete = storage.get_update(&job_name).await.expect("get_update after delete must succeed");
    assert!(after_delete.is_none(), "delete_update must remove the row addressed by update_name");
}
