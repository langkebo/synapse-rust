use super::*;

#[tokio::test]
async fn test_db_create_update() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let suffix = bu_unique_suffix();
    let request = CreateBackgroundUpdateRequest {
        job_name: format!("job_{suffix}"),
        job_type: "migration".to_string(),
        description: Some("Test migration".to_string()),
        table_name: Some("events".to_string()),
        column_name: None,
        total_items: Some(1000),
        batch_size: Some(500),
        sleep_ms: Some(200),
        depends_on: None,
        metadata: None,
    };

    let update = storage.create_update(request).await.expect("Failed to create update");

    assert_eq!(update.job_name, format!("job_{suffix}"));
    assert_eq!(update.job_type, "migration");
    assert_eq!(update.status, "pending");
    assert_eq!(update.total_items, 1000);
    assert_eq!(update.batch_size, 500);
    assert_eq!(update.sleep_ms, 200);
    assert_eq!(update.max_retries, 3);
    assert_eq!(update.processed_items, 0);
    assert!(update.created_ts.unwrap_or(0) > 0);
}

#[tokio::test]
async fn test_db_create_update_defaults() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let suffix = bu_unique_suffix();
    let request = CreateBackgroundUpdateRequest {
        job_name: format!("job_{suffix}"),
        job_type: "custom".to_string(),
        description: None,
        table_name: None,
        column_name: None,
        total_items: None,
        batch_size: None,
        sleep_ms: None,
        depends_on: None,
        metadata: None,
    };

    let update = storage.create_update(request).await.expect("Failed to create update with defaults");

    assert_eq!(update.total_items, 0);
    assert_eq!(update.batch_size, 100);
    assert_eq!(update.sleep_ms, 1000);
    assert_eq!(update.max_retries, 3);
}

#[tokio::test]
async fn test_db_get_update_found_and_missing() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();
    insert_update_row(&pool, "test_job_1", "pending", now, 100, 0, 0, 3).await;

    let found = storage.get_update("test_job_1").await.expect("Failed to get update");
    assert!(found.is_some());
    let found = found.unwrap();
    assert_eq!(found.job_name, "test_job_1");
    assert_eq!(found.status, "pending");

    let missing = storage.get_update("nonexistent_job").await.expect("Failed to query missing");
    assert!(missing.is_none());
}

#[tokio::test]
async fn test_db_get_all_updates_empty() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let (rows, next) = storage.get_all_updates(10, None).await.expect("Failed to get all updates");

    assert!(rows.is_empty());
    assert!(next.is_none());
}

#[tokio::test]
async fn test_db_get_all_updates_pagination() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let base_ts = 2_000_000_000_000i64;

    // Insert 3 rows with distinct timestamps
    for i in 0..3i64 {
        insert_update_row(&pool, &format!("job_{i}"), "pending", base_ts + i * 1000, 100, 0, 0, 3).await;
    }

    // First page: limit 2
    let (rows, next) = storage.get_all_updates(2, None).await.expect("Failed to get first page");
    assert_eq!(rows.len(), 2);
    assert!(next.is_some());
    // ORDER BY created_ts DESC — newest first
    assert_eq!(rows[0].job_name, "job_2");
    assert_eq!(rows[1].job_name, "job_1");

    // Second page: use cursor
    let (rows2, next2) = storage.get_all_updates(2, next).await.expect("Failed to get second page");
    assert_eq!(rows2.len(), 1);
    assert!(next2.is_none());
    assert_eq!(rows2[0].job_name, "job_0");
}

#[tokio::test]
async fn test_db_get_updates_by_status() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();

    insert_update_row(&pool, "pending_1", "pending", now, 100, 0, 0, 3).await;
    insert_update_row(&pool, "running_1", "running", now, 100, 50, 0, 3).await;
    insert_update_row(&pool, "pending_2", "pending", now, 200, 0, 0, 3).await;

    let pending = storage.get_updates_by_status("pending").await.expect("Failed to get pending");
    assert_eq!(pending.len(), 2);

    let running = storage.get_updates_by_status("running").await.expect("Failed to get running");
    assert_eq!(running.len(), 1);

    let completed = storage.get_updates_by_status("completed").await.expect("Failed to get completed");
    assert!(completed.is_empty());
}

#[tokio::test]
async fn test_db_get_pending_and_running_updates() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();

    insert_update_row(&pool, "p1", "pending", now, 100, 0, 0, 3).await;
    insert_update_row(&pool, "r1", "running", now, 100, 50, 0, 3).await;

    let pending = storage.get_pending_updates().await.expect("Failed to get pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].job_name, "p1");

    let running = storage.get_running_updates().await.expect("Failed to get running");
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].job_name, "r1");
}

#[tokio::test]
async fn test_db_update_status_running() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();
    insert_update_row(&pool, "status_job", "pending", now, 100, 0, 0, 3).await;

    let updated = storage
        .update_status("status_job", "running")
        .await
        .expect("Failed to update status to running")
        .expect("status_job row should exist");

    assert_eq!(updated.status, "running");
    assert!(updated.started_ts.is_some());
    assert!(updated.updated_ts.is_some());
}

#[tokio::test]
async fn test_db_update_status_completed() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();
    insert_update_row(&pool, "complete_job", "running", now, 100, 100, 0, 3).await;

    let updated = storage
        .update_status("complete_job", "completed")
        .await
        .expect("Failed to update status to completed")
        .expect("complete_job row should exist");

    assert_eq!(updated.status, "completed");
    assert!(updated.completed_ts.is_some());
}

#[tokio::test]
async fn test_db_update_progress() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();
    insert_update_row(&pool, "progress_job", "running", now, 100, 0, 0, 3).await;

    let updated = storage
        .update_progress("progress_job", 25, Some(100))
        .await
        .expect("Failed to update progress")
        .expect("progress_job row should exist");

    assert_eq!(updated.processed_items, 25);
    assert_eq!(updated.total_items, 100);

    // Update again without total_items (should keep existing total)
    let updated2 = storage
        .update_progress("progress_job", 25, None)
        .await
        .expect("Failed to update progress again")
        .expect("progress_job row should exist");
    assert_eq!(updated2.processed_items, 50);
    assert_eq!(updated2.total_items, 100);
}

#[tokio::test]
async fn test_db_set_error() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();
    insert_update_row(&pool, "error_job", "running", now, 100, 50, 0, 3).await;

    let updated = storage
        .set_error("error_job", "DB connection lost")
        .await
        .expect("Failed to set error")
        .expect("error_job row should exist");

    assert_eq!(updated.status, "failed");
    assert_eq!(updated.error_message.as_deref(), Some("DB connection lost"));
    assert_eq!(updated.retry_count, 1);
}

#[tokio::test]
async fn test_db_delete_update() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);
    let now = current_timestamp_millis();
    insert_update_row(&pool, "delete_job", "completed", now, 100, 100, 0, 3).await;

    assert!(
        storage.delete_update("delete_job").await.expect("Failed to delete update"),
        "existing row must report true"
    );

    let after = storage.get_update("delete_job").await.expect("Failed to get update");
    assert!(after.is_none());

    assert!(
        !storage.delete_update("delete_job").await.expect("Deleting an unknown job must not error"),
        "second delete must report false"
    );
}

#[tokio::test]
async fn test_db_acquire_lock_success() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);

    let acquired = storage.acquire_lock("lock_1", "worker_1", 60_000).await.expect("Failed to acquire lock");
    assert!(acquired);

    let is_locked = storage.is_locked("lock_1").await.expect("Failed to check lock");
    assert!(is_locked);
}

#[tokio::test]
async fn test_db_acquire_lock_contention() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);

    // First worker acquires the lock
    let first = storage.acquire_lock("lock_2", "worker_1", 60_000).await.expect("Failed to acquire lock");
    assert!(first);

    // Second worker tries while lock is active → should fail
    let second = storage.acquire_lock("lock_2", "worker_2", 60_000).await.expect("Failed to acquire lock");
    assert!(!second);
}

#[tokio::test]
async fn test_db_acquire_lock_after_expiry() {
    let pool = match get_bu_test_pool().await {
        Some(p) => p,
        None => return,
    };
    let storage = BackgroundUpdateStorage::new(&pool);

    // Acquire with very short duration
    let first = storage.acquire_lock("lock_3", "worker_1", 1).await.expect("Failed to acquire lock");
    assert!(first);

    // Expire it deterministically: back-date `expires_at` instead of sleeping
    // and hoping the 1ms TTL has elapsed on a loaded machine.
    expire_lock(&pool, "lock_3").await;

    // Second worker should now acquire the expired lock
    let second = storage.acquire_lock("lock_3", "worker_2", 60_000).await.expect("Failed to acquire lock");
    assert!(second);
}
