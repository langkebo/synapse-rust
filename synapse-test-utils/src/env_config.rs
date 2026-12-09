use super::*;

// RwLock to prevent deadlock between init_template_schema (write lock, ALTER
// TABLE on template) and clone_schema_from_template (read lock, CREATE TABLE
// LIKE on template). Without this, the ALTER TABLE's AccessExclusiveLock and
// CREATE TABLE LIKE's AccessShareLock deadlock on first run when OnceCell
// initialization is retried after a runtime cancellation.
pub(crate) static TEMPLATE_RW_LOCK: TokioRwLock<()> = TokioRwLock::const_new(());

// Lowered 40 → 10 on 2026-10-19. The 40 ceiling was never demand (see the
// model below), but it let a single fixture hold up to 40 server backends at
// ~10 MB each, and the 16 GB host swapped out with 10 test processes before
// `max_connections` was ever reached. 10 still exceeds what any fixture asks
// for (queries are serial) while bounding the worst case to
// `test-threads × 10`.
pub(crate) const DEFAULT_TEST_DB_MAX_CONNECTIONS: u32 = 10;
pub(crate) const DEFAULT_TEST_DB_MIN_CONNECTIONS: u32 = 0;
pub(crate) const DEFAULT_TEST_DB_CONNECT_TIMEOUT_SECS: u64 = 30;
pub(crate) const DEFAULT_TEST_DB_ACQUIRE_TIMEOUT_SECS: u64 = 30;
pub(crate) const DEFAULT_TEST_DB_IDLE_TIMEOUT_SECS: u64 = 60;
pub(crate) const DEFAULT_TEST_DB_MAX_LIFETIME_SECS: u64 = 300;
pub(crate) const DEFAULT_TEST_DB_INIT_TIMEOUT_SECS: u64 = 300;
// P1: raised from 8 → 12 to match nextest ci test-threads=12.
//
// Connection-budget accounting (recalibrated 2026-09-19 — see
// `tests/unit/test_connection_budget_tests.rs`):
//
//   - `tests/common::get_test_pool_async()` builds a NEW pool per test, so each
//     concurrently running test owns a pool whose *ceiling* is
//     `DEFAULT_TEST_DB_MAX_CONNECTIONS = 40`.
//   - That ceiling is not demand. `DEFAULT_TEST_DB_MIN_CONNECTIONS = 0` (sqlx
//     opens lazily) and every DB fixture issues its queries serially — the
//     isolated pool documents this and caps itself at `max_connections(1)`.
//   - The budget therefore counts **demand**: `test-threads × connections held
//     per test` + a reserve for the admin/template/clone pools, which at
//     test-threads=12 is 12 × 1 + 20 = 32 ≤ 100.
//   - The earlier model (`12 × 40 = 480 > 100`) described a violation that never
//     happened and was only `println!`-ed, so it enforced nothing. The gate now
//     asserts the demand model and can go red (raise test-threads or the
//     per-test constant).
//
// History: the same commit reported "1417 passed / 9 flagged" at low load and
// "1408 passed, 12 failed, 7 timed out" under load, while the timed-out set
// passed 13/13 when re-run serially — starvation, not a code defect (see
// 已删除的 P0 基线记录 §2.2.1). Keep heavy groups on low
// `--test-threads`, or lower TEST_DB_MAX_CONNECTIONS.
pub(crate) const DEFAULT_TEST_DB_SHARED_CLONE_CONCURRENCY: usize = 12;
pub(crate) const TEST_TEMPLATE_SCHEMA_REVISION: u32 = 2;

/// The `EnvLockGuard` struct.
pub struct EnvLockGuard {
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

/// The `EnvGuard` struct.
pub struct EnvGuard {
    original_values: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    /// See [`new`].
    /// See [`new`].
    pub fn new() -> Self {
        Self { original_values: Vec::new() }
    }

    /// See [`set`].
    pub fn set<K, V>(&mut self, key: K, value: V)
    where
        K: Into<String>,
        V: Into<String>,
    {
        let key = key.into();
        let value = value.into();
        self.capture_original_value(&key);
        std::env::set_var(&key, &value);
    }

    /// See [`remove`].
    pub fn remove<K>(&mut self, key: K)
    where
        K: Into<String>,
    {
        let key = key.into();
        self.capture_original_value(&key);
        std::env::remove_var(&key);
    }

    fn capture_original_value(&mut self, key: &str) {
        if self.original_values.iter().any(|(existing_key, _)| existing_key == key) {
            return;
        }

        self.original_values.push((key.to_string(), std::env::var(key).ok()));
    }
}

impl Default for EnvGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.original_values.iter().rev() {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// See [`env_lock`].
pub fn env_lock() -> EnvLockGuard {
    EnvLockGuard { _guard: TEST_ENV_LOCK.blocking_lock() }
}

/// See [`env_lock_async`].
pub async fn env_lock_async() -> EnvLockGuard {
    EnvLockGuard { _guard: TEST_ENV_LOCK.lock().await }
}

pub(crate) fn env_u32(key: &str) -> Option<u32> {
    std::env::var(key).ok().and_then(|value| value.trim().parse::<u32>().ok())
}

pub(crate) fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok().and_then(|value| value.trim().parse::<u64>().ok())
}

pub(crate) fn env_usize(key: &str) -> Option<usize> {
    std::env::var(key).ok().and_then(|value| value.trim().parse::<usize>().ok())
}

pub(crate) fn env_string(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

/// See [`configured_test_pool_max_connections`].
pub fn configured_test_pool_max_connections() -> u32 {
    env_u32("TEST_DB_MAX_CONNECTIONS").filter(|value| *value > 0).unwrap_or(DEFAULT_TEST_DB_MAX_CONNECTIONS)
}

/// See [`configured_test_pool_min_connections`].
pub fn configured_test_pool_min_connections() -> u32 {
    env_u32("TEST_DB_MIN_CONNECTIONS")
        .map_or(DEFAULT_TEST_DB_MIN_CONNECTIONS, |value| value.min(configured_test_pool_max_connections()))
}

/// See [`configured_test_pool_connect_timeout`].
pub fn configured_test_pool_connect_timeout() -> Duration {
    Duration::from_secs(env_u64("TEST_DB_CONNECT_TIMEOUT_SECS").unwrap_or(DEFAULT_TEST_DB_CONNECT_TIMEOUT_SECS))
}

/// See [`configured_test_pool_acquire_timeout`].
pub fn configured_test_pool_acquire_timeout() -> Duration {
    Duration::from_secs(env_u64("TEST_DB_ACQUIRE_TIMEOUT_SECS").unwrap_or(DEFAULT_TEST_DB_ACQUIRE_TIMEOUT_SECS))
}

/// See [`configured_test_pool_idle_timeout`].
pub fn configured_test_pool_idle_timeout() -> Duration {
    Duration::from_secs(env_u64("TEST_DB_IDLE_TIMEOUT_SECS").unwrap_or(DEFAULT_TEST_DB_IDLE_TIMEOUT_SECS))
}

/// See [`configured_test_pool_max_lifetime`].
pub fn configured_test_pool_max_lifetime() -> Duration {
    Duration::from_secs(env_u64("TEST_DB_MAX_LIFETIME_SECS").unwrap_or(DEFAULT_TEST_DB_MAX_LIFETIME_SECS))
}

/// See [`configured_test_db_init_timeout`].
pub fn configured_test_db_init_timeout() -> Duration {
    Duration::from_secs(env_u64("TEST_DB_INIT_TIMEOUT_SECS").unwrap_or(DEFAULT_TEST_DB_INIT_TIMEOUT_SECS))
}

/// 建立单连接的管理池：带握手重试、统一超时与错误文案。
pub(crate) async fn connect_admin_pool(database_url: &str, connect_timeout: Duration) -> Result<PgPool, String> {
    tokio::time::timeout(
        connect_timeout,
        synapse_common::test_isolation::connect_pool_with_handshake_retry(database_url, 1, Duration::from_secs(5)),
    )
    .await
    .map_err(|_| format!("failed to connect admin pool: timed out after {connect_timeout:?}"))?
    .map_err(|error| format!("failed to connect admin pool: {error}"))
}

/// See [`configured_shared_clone_concurrency`].
pub fn configured_shared_clone_concurrency() -> usize {
    let default = if is_low_memory_environment() { 6 } else { DEFAULT_TEST_DB_SHARED_CLONE_CONCURRENCY };
    env_usize("TEST_DB_SHARED_CLONE_CONCURRENCY").filter(|value| *value > 0).unwrap_or(default)
}

/// See [`configured_test_db_template_schema`].
pub fn configured_test_db_template_schema() -> Option<String> {
    env_string("TEST_DB_TEMPLATE_SCHEMA")
}

/// Take the schema's **connection lease** on `conn`.
///
/// The lock is session-scoped and **shared**, so PostgreSQL releases it when the
/// connection closes, several connections of the same pool may hold it at once,
/// and the janitor's *exclusive* `pg_try_advisory_lock` (see
/// `synapse_common::test_schema_guard::schema_lease_key`) succeeds only once
/// none of them is open. This is what keeps a per-test schema alive while a
/// service holds only an inner `PgPool` clone (`(**pool).clone()`) after the
/// fixture dropped its `Arc<PgPool>` — the §1.9.1 media flake.
pub(crate) async fn attach_schema_lease(conn: &mut sqlx::PgConnection, schema: &str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_lock_shared($1)").bind(schema_lease_key(schema)).execute(&mut *conn).await?;
    Ok(())
}
