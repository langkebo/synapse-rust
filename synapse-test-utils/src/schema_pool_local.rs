use super::*;

// ============================================================================
// Schema pool (P0 optimization): reuse TRUNCATEd schemas across tests
// ============================================================================
//
// Before: every test called `clone_schema_from_template()` which runs a heavy
// PL/pgSQL DO block (CREATE SCHEMA + CREATE TABLE LIKE x N + DROP/CREATE
// INDEX + seed copy + sequences + views) — 35-60s per test on a cold DB.
//
// After: the first N tests clone schemas (N = parallelism). On Drop, each
// schema is TRUNCATEd (fast — ~1-2s) and pushed to SCHEMA_POOL. Subsequent
// tests pop a pre-TRUNCATEd schema from the pool, skipping the clone entirely.
//
// Expected speedup: 35-60s → 1-3s per test (15-20x faster).
//
// Design notes: the pool stores names, not `PgPool`s (a pool dies with its
// runtime); cleanup runs on a process-lifetime runtime because `Drop::drop` is
// sync; corrupted schemas (DROP TABLE / ALTER) are DROPped instead of pooled.

pub(crate) static SCHEMA_POOL: TokioMutex<Vec<ParkedSchema>> = TokioMutex::const_new(Vec::new());

// ============================================================================
// Schema lifecycle — delegated to the shared janitor
// ============================================================================
//
// This module used to keep its own `PENDING_SCHEMA_RETURNS` registry plus a
// `schedule_pending_schema_cleanup()` sweep invoked on the *next* pool
// acquisition. That design is structurally broken under cargo-nextest, which
// runs exactly one test case per process: the "next acquisition" never happens
// in the process that created the schema, so every schema leaked. That is how
// the local test database reached 23,662 leftover schemas
// (docs/audit/P5_test_schema_accumulation_2026-09-12.md).
//
// Cleanup is owned by `synapse_common::test_schema_guard`: the janitor watches
// each pool's weak reference (atexit join as backstop), identically under
// `cargo test` (many tests per process) and nextest (one per process).
//
// The P0 TRUNCATE-and-reuse optimization is preserved via
// `pooled_schema_cleanup`: `on_release` TRUNCATEs the schema and parks its name
// for the next test. *Where* the name is parked depends on the runner:
//   * `cargo test` (many tests per process) parks it in the process-local
//     `SCHEMA_POOL` below;
//   * nextest (one test per process) parks it in the **database** — see
//     "Cross-process schema pool" below — because a name parked in a dying
//     process is worth nothing. Both cleanup paths park there, including
//     `on_exit`: the exit drain runs right after the single test, so an
//     unconditional DROP at exit would throw away the schema this design exists
//     to reuse.
// Under `cargo test` the `on_exit` path stays a plain DROP — returning a name to
// a pool that is about to die is pointless.
//
// Schemas parked in `SCHEMA_POOL` as *names* (no live pool) are reclaimed in two
// independent ways, because they cover different situations:
//   1. **Idle TTL reclaimer** (2026-09-22): a one-time background thread drops
//      names parked longer than [`SCHEMA_POOL_IDLE_TTL`]. A long-lived process
//      (`cargo test` with many tests) therefore cannot accumulate parked names
//      without bound — this is the part that used to be missing.
//   2. **Process-exit drain**: the janitor's exit callback drops whatever is
//      still parked when the process ends. The TTL thread cannot help there (it
//      only runs while the process lives), so the exit drain stays.
pub(crate) static SCHEMA_POOL_EXIT_DRAIN_ONCE: Once = Once::new();
pub(crate) static SCHEMA_POOL_IDLE_RECLAIMER_ONCE: Once = Once::new();

/// How long a parked reusable schema name may sit idle before the reclaimer
/// drops it. Longer than any plausible gap between two tests in one process
/// (the pool exists to bridge exactly that gap), short enough that a long
/// `cargo test` run cannot accumulate names.
pub(crate) const SCHEMA_POOL_IDLE_TTL: Duration = Duration::from_secs(60);
/// How often the idle reclaimer sweeps the pool.
pub(crate) const SCHEMA_POOL_SWEEP_INTERVAL: Duration = Duration::from_secs(15);

/// One parked reusable schema name plus when it was parked.
pub(crate) struct ParkedSchema {
    pub(crate) name: String,
    pub(crate) parked_at: std::time::Instant,
}

/// Removes and returns the names parked for at least `ttl` (pure, testable).
pub(crate) fn take_expired(pool: &mut Vec<ParkedSchema>, now: std::time::Instant, ttl: Duration) -> Vec<String> {
    let mut kept = Vec::with_capacity(pool.len());
    let mut expired = Vec::new();
    for parked in pool.drain(..) {
        if now.saturating_duration_since(parked.parked_at) >= ttl {
            expired.push(parked.name);
        } else {
            kept.push(parked);
        }
    }
    *pool = kept;
    expired
}

// Serialize background schema cleanup (TRUNCATE + re-seed) to a single concurrent
// task. Each TRUNCATE acquires ACCESS EXCLUSIVE locks on ~111 tables; running
// several concurrently with foreground clone DO-blocks (which take ~1000 locks
// each) exhausts PostgreSQL's shared lock table (`max_locks_per_transaction`)
// and triggers "out of shared memory" at modest test parallelism. One-at-a-time
// cleanup keeps peak lock pressure bounded without blocking test execution.
//
// Held through an `Arc` and taken with `acquire_owned`: a borrowed
// `SemaphorePermit<'a>` keeps a `&Semaphore` in the cleanup future's state, and
// that makes the future fail the `Send` check ("not general enough") where the
// janitor's blocking bridge requires it.
pub(crate) static CLEANUP_SEMAPHORE: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));

/// Env kill-switch for the schema-pool reuse fast path in
/// `prepare_shared_test_pool`. Set `TEST_SCHEMA_POOL_REUSE=0` to fall back to
/// the previous clone-only behaviour (used to bisect regressions).
pub(crate) fn test_schema_pool_reuse_enabled() -> bool {
    std::env::var("TEST_SCHEMA_POOL_REUSE").is_ok_and(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
}
