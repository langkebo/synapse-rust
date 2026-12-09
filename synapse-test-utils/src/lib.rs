//! Shared test infrastructure used by the root crate, the extracted HTTP crate
//! and the integration/unit test targets: per-test schema leasing, environment
//! guards, pooled/template test databases.
//!
//! Extracted from the root crate's `src/test_utils.rs` so that `synapse-web` can
//! use it without depending on the root crate (B4-5b).

// Test code may use unwrap/expect/panic per Rust testing idiom; production lib
// code is held to the strict clippy config in [lints].
#![warn(clippy::let_underscore_must_use, let_underscore_drop)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
#![cfg_attr(test, allow(clippy::let_underscore_must_use, let_underscore_drop))]

use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;
use synapse_common::current_timestamp_millis;
use synapse_common::test_schema_guard::{
    drop_schema_blocking, drop_schema_cleanup, drop_schema_if_unleased_blocking, register_exit_callback,
    register_schema_cleanup, release_schema_lease, run_cleanup_blocking_outcome_lazy, running_under_nextest,
    schema_lease_key, try_acquire_schema_lease, CleanupFn, CleanupOutcome, SchemaCleanup,
};
use synapse_services::database_initializer::{DatabaseInitMode, DatabaseInitService};
use tokio::sync::OnceCell;
use tokio::sync::{Mutex as TokioMutex, RwLock as TokioRwLock, Semaphore};

mod memory_guard;
use memory_guard::is_low_memory_environment;
use redact_db_url::redact_db_url;
mod db_isolation;
mod redact_db_url;

/// sqlx 0.9 要求动态 SQL 显式声明为可信；本模块里的 SQL 全由本地标识符拼装。
fn safe(sql: impl Into<String>) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(sql.into())
}

/// Process-wide cache of the resolved test database URL.
///
/// Mirrors `synapse_services::test_utils::RESOLVED_TEST_DB_URL`. Each isolated
/// test pool previously re-probed every candidate URL (building and dropping a
/// probe `PgPool` each time); under `--workspace --lib --test-threads=N` with
/// thousands of DB-backed tests this connection churn collides with the
/// server's connection limit and surfaces as spurious `PoolTimedOut`
/// ("Operation timed out", P0-1 gate drift,
/// docs/audit/AUDIT_SUMMARY_2026-09-12.md). Resolving once per process and
/// reusing the URL cuts that churn to a single probe.
static RESOLVED_TEST_DB_URL: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));
/// Static `TEST_ENV_LOCK`.
pub static TEST_ENV_LOCK: LazyLock<TokioMutex<()>> = LazyLock::new(|| TokioMutex::new(()));
static TEMPLATE_SCHEMA_NAME: OnceCell<String> = OnceCell::const_new();
// Cached table names for the template schema. The template is created once and
// never modified, so these are populated lazily on first use and reused across
// all tests. This eliminates repeated slow `pg_tables`/`pg_class` queries
// (each taking 1.6-8s under parallel test load due to catalog lock contention).
static TEMPLATE_TABLE_NAMES: OnceCell<Vec<String>> = OnceCell::const_new();
static SHARED_CLONE_SEMAPHORE: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(configured_shared_clone_concurrency()));

mod acquire_pool;
mod db_url;
mod env_config;
mod lease_cleanup;
mod pool_prepare;
mod schema_pool_db;
mod schema_pool_local;
mod template_clone;
mod template_schema;
mod template_schema_ops;

pub(crate) use acquire_pool::*;
pub use db_url::*;
pub use env_config::*;
pub use lease_cleanup::*;
pub use pool_prepare::*;
pub(crate) use schema_pool_db::*;
pub(crate) use schema_pool_local::*;
pub(crate) use template_clone::*;
pub use template_schema::*;
pub use template_schema_ops::*;

/// Regression for the pooled-schema reset: a recycled schema must survive a
/// default-id insert into a table the pool re-seeds.
#[cfg(test)]
mod pooled_schema_reseed_tests;

/// Tests for the cross-process schema pool table (the nextest path): a name
/// parked by one process must reach exactly one later process, and a name that
/// can no longer serve a test must never be handed out.
///
/// These drive the pool helpers directly against a throwaway schema (`CREATE
/// SCHEMA`, no template clone) so they stay cheap.
#[cfg(test)]
mod db_schema_pool_tests;

/// Tests for the `SCHEMA_POOL` idle-TTL reclaimer (sweep A10).
#[cfg(test)]
mod schema_pool_idle_reclaimer_tests {
    use super::{sweep_idle_parked_schemas, take_expired, ParkedSchema, SCHEMA_POOL, SCHEMA_POOL_IDLE_TTL};
    use std::time::{Duration, Instant};

    fn parked(name: &str, parked_at: Instant) -> ParkedSchema {
        ParkedSchema { name: name.to_string(), parked_at }
    }

    /// The predicate: a name is expired exactly at the TTL boundary, not before.
    /// Parked names must survive a sweep while they are still fresh, otherwise
    /// the reuse fast path (the whole point of the pool) would never pay off.
    #[test]
    fn takes_only_names_parked_for_at_least_the_ttl() {
        let now = Instant::now();
        let ttl = Duration::from_secs(60);
        let mut pool = vec![
            parked("test_fresh", now),
            parked("test_at_boundary", now - ttl),
            parked("test_stale", now - Duration::from_secs(61)),
        ];

        let expired = take_expired(&mut pool, now, ttl);

        assert_eq!(
            expired,
            vec!["test_at_boundary".to_string(), "test_stale".to_string()],
            "only names at or past the TTL may be taken"
        );
        assert_eq!(pool.len(), 1, "the fresh name must stay parked");
        assert_eq!(pool[0].name, "test_fresh");
    }

    /// A sweep that finds nothing must be a no-op, and an empty pool must not
    /// panic — the thread runs this every 15s for the whole process lifetime.
    #[test]
    fn sweeping_a_fresh_or_empty_pool_takes_nothing() {
        let now = Instant::now();
        let ttl = Duration::from_secs(60);
        let mut fresh = vec![parked("test_fresh", now)];
        assert!(take_expired(&mut fresh, now, ttl).is_empty());
        assert_eq!(fresh.len(), 1);

        let mut empty: Vec<ParkedSchema> = Vec::new();
        assert!(take_expired(&mut empty, now, ttl).is_empty());
        assert!(empty.is_empty());
    }

    /// The real thing: a parked name that has outlived the TTL must be gone from
    /// the database after one sweep, driven through the same
    /// `sweep_idle_parked_schemas` the reclaimer thread calls.
    ///
    /// The schema is asserted **present** before the sweep and **absent** after
    /// it. Without the first half a wrong query (`to_regnamespace` typo, wrong
    /// bind) would return `None` either way and the test would pass while
    /// proving nothing — the same "gate that cannot go red" shape the repo has
    /// been bitten by before.
    #[tokio::test]
    async fn expired_parked_schema_is_dropped_from_the_database() {
        if std::env::var("TEST_DATABASE_URL").is_err() {
            eprintln!(
                "SKIPPING expired_parked_schema_is_dropped_from_the_database: TEST_DATABASE_URL is unset, so \
                 this proves nothing."
            );
            return;
        }
        let database_url = crate::resolve_test_database_url().await.expect("database url");
        let template_name = crate::get_template_schema_name(&database_url).await.expect("template");
        let (pool, schema_name) =
            crate::clone_schema_from_template(&database_url, &template_name).await.expect("clone a schema");
        // The janitor owns the schema from here on: if this test fails before the
        // sweep, the name is dropped when the pool's last `Arc` goes away rather
        // than leaking until the process ends.
        synapse_common::test_schema_guard::register_schema_cleanup(
            &pool,
            &schema_name,
            synapse_common::test_schema_guard::SchemaCleanup::drop_only(&database_url, &schema_name),
        );
        // Close before parking: the cloned pool holds a shared connection lease,
        // and the sweep (like the exit drain) is a plain DROP that does not wait
        // for leases — holding the pool open would leave it pointed at a schema
        // that no longer exists.
        pool.close().await;
        drop(pool);

        // Back-date by a full TTL: the production TTL is used rather than zero
        // so the sweep cannot take a name another test parked concurrently.
        SCHEMA_POOL.lock().await.push(parked(&schema_name, Instant::now() - SCHEMA_POOL_IDLE_TTL));
        let admin = sqlx::PgPool::connect(&database_url).await.expect("admin pool");
        let before: Option<String> = sqlx::query_scalar("SELECT to_regnamespace($1)::text")
            .bind(&schema_name)
            .fetch_one(&admin)
            .await
            .expect("query pg_namespace — a failure here would make the absence assertion below vacuous");
        assert_eq!(before.as_deref(), Some(schema_name.as_str()), "precondition: the clone must exist");

        let dropped = sweep_idle_parked_schemas(&database_url, Instant::now(), SCHEMA_POOL_IDLE_TTL);

        assert!(dropped >= 1, "the schema parked beyond the TTL must have been taken");
        let after: Option<String> = sqlx::query_scalar("SELECT to_regnamespace($1)::text")
            .bind(&schema_name)
            .fetch_one(&admin)
            .await
            .expect("query pg_namespace — a failure here would make the absence assertion below vacuous");
        admin.close().await;
        assert!(
            after.is_none(),
            "sweep_idle_parked_schemas reported dropping {schema_name} but it still exists: {after:?}"
        );
    }
}

/// Test-build-only schema-cleanup exit hook (B'). See the module docs.
///
/// The implementation is the shared `synapse-common/tests-support/` file — one
/// copy for all five test builds, not one per crate.
#[cfg(test)]
#[path = "../../synapse-common/tests-support/exit_hook_impl.rs"]
mod test_exit_hook;
