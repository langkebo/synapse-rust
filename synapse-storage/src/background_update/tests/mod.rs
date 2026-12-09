use super::*;

use std::sync::atomic::{AtomicU64, Ordering};

mod db1;
mod db2;
mod unit;

static BU_TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn bu_unique_suffix() -> u64 {
    BU_TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
}

// reason: `insert_update_row` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
#[allow(clippy::too_many_arguments)]
async fn insert_update_row(
    pool: &PgPool,
    update_name: &str,
    status: &str,
    created_ts: i64,
    total_items: i32,
    processed_items: i32,
    retry_count: i32,
    max_retries: i32,
) {
    sqlx::query(
        r#"
        INSERT INTO background_updates (
            update_name, job_name, job_type, status, created_ts, progress,
            total_items, processed_items, retry_count, max_retries, batch_size, sleep_ms,
            depends_on, metadata
        )
        VALUES ($1, $1, 'test_type', $2, $3, '{}', $4, $5, $6, $7, 100, 100, '[]', '{}')
        "#,
    )
    .bind(update_name)
    .bind(status)
    .bind(created_ts)
    .bind(total_items)
    .bind(processed_items)
    .bind(retry_count)
    .bind(max_retries)
    .execute(pool)
    .await
    .expect("Failed to insert test update row");
}

/// Back-date a lock's `expires_at` into the past.
///
/// Waiting for a 1ms TTL with `sleep(50ms)` is a fixed-window wait: on a loaded
/// machine the assertion can run before the row is visible as expired. Pushing
/// the deadline backwards makes expiry an observable fact rather than a guess.
async fn expire_lock(pool: &PgPool, lock_name: &str) {
    sqlx::query(
        "UPDATE background_update_locks \
         SET expires_at = (EXTRACT(EPOCH FROM NOW()) * 1000)::bigint - 1000 \
         WHERE lock_name = $1",
    )
    .bind(lock_name)
    .execute(pool)
    .await
    .expect("Failed to back-date lock expiry");
}

/// Per-test pool cloned from the migrated v12 template.
///
/// This used to be `prepare_empty_isolated_test_pool()` plus a hand-rolled
/// `CREATE TABLE background_updates (…)` whose `update_name` was nullable and
/// which carried no UNIQUE constraint — the toy schema hid both D-31
/// (`create_update` never wrote the NOT NULL `update_name`) and the duplicate-name
/// conflict. DB tests must run against the real migrated schema (D-36).
async fn get_bu_test_pool() -> Option<Arc<PgPool>> {
    match crate::test_isolation::isolated_test_pool().await {
        Ok(guard) => Some(guard.pool()),
        Err(error) => {
            tracing::warn!("Skipping background_update DB test because test database is unavailable: {error}");
            None
        }
    }
}
