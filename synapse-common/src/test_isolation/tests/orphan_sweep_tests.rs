//! The isolated-pool clone path must sweep schemas orphaned by dead processes
//! before it clones, the same way `synapse-test-utils` does.

use super::*;

/// The isolated-pool path sweeps orphaned schemas before it clones.
///
/// `IsolatedTestPool::new` resolves its URL itself and never goes through
/// `synapse-test-utils`, so the sweep that crate runs per process did not
/// cover it: measured 2026-12-08, 116 stamped `test_<pid>_1_<nanos>` schemas
/// from killed runs had piled up in `synapse_test`, and every clone paid for
/// them in catalog reads. A process killed by a slow-timeout cannot clean up
/// after itself, so the next process must.
#[tokio::test]
async fn isolated_pool_sweeps_orphans_left_by_dead_processes() {
    let Some(url) = test_database_url() else {
        return;
    };
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("admin pool");

    // `pid = 0` sorts before every real `test_<pid>_...` name, so the sweep's
    // per-process drop budget cannot defer this orphan behind real backlog.
    // The stamp is an hour old: well past `ORPHAN_SCHEMA_MIN_AGE`.
    let an_hour_ago_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos()
        .saturating_sub(Duration::from_secs(3600).as_nanos());
    let orphan = format!("test_0_0_{an_hour_ago_nanos}");
    sqlx::query(sqlx::AssertSqlSafe(format!(r#"DROP SCHEMA IF EXISTS "{orphan}" CASCADE"#)))
        .execute(&admin)
        .await
        .expect("clear the decoy");
    sqlx::query(sqlx::AssertSqlSafe(format!(r#"CREATE SCHEMA "{orphan}""#)))
        .execute(&admin)
        .await
        .expect("plant the decoy orphan");

    // A panic in the pool-under-test must not leak the decoy into the very
    // backlog this test is about.
    // `catch_unwind` is synchronous, so the closure only *builds* the pinned
    // future and the `.await` runs on its result. Returning the future
    // un-pinned from the closure does not compile, and a closure whose
    // future is never awaited makes this test pass without running anything.
    let pool_future = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let baseline = "CREATE TABLE sweep_tbl (id BIGSERIAL PRIMARY KEY);";
        Box::pin(IsolatedTestPool::new(baseline))
    }))
    .expect("building the isolated pool future panicked");
    let outcome = pool_future.await;
    // Clean up only once the decoy has been counted, and only when the sweep
    // left it behind.
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_namespace WHERE nspname = $1")
        .bind(&orphan)
        .fetch_one(&admin)
        .await
        .expect("count the decoy");
    if remaining > 0 {
        let _ = sqlx::query(sqlx::AssertSqlSafe(format!(r#"DROP SCHEMA IF EXISTS "{orphan}" CASCADE"#)))
            .execute(&admin)
            .await;
    }
    outcome.expect("isolated pool construction failed");

    assert_eq!(remaining, 0, "the isolated-pool path must reclaim an orphan left behind by a dead process");

    admin.close().await;
}
