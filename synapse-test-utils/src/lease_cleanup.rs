use super::*;

// ============================================================================
// Schema pool (P0 optimization): LeasedSchema + acquire_pooled_schema
// ============================================================================

pub(crate) struct LeasedSchemaInner {
    /// Shared poison flag: if a destructive test sets this, the
    /// janitor DROPs the schema on release instead of reusing it.
    /// Only field accessed outside the janitor (via `poison()`).
    poisoned: Arc<AtomicBool>,
}

/// A schema leased from the pool. On release (drop of the last
/// `Arc<PgPool>`) the schema is either TRUNCATEd and returned to
/// `SCHEMA_POOL` for reuse by subsequent tests, or DROPped if it has
/// been poisoned.
///
/// Cleanup is delegated to the shared janitor in `synapse_common::test_schema_guard`
/// (`register_schema_cleanup`): the janitor polls the pool's `Weak`
/// reference and runs the cleanup as soon as the last `Arc<PgPool>`
/// is released, with an `atexit` join as the deterministic backstop.
/// This works identically under `cargo test` (many tests per process,
/// reuse pays off via TRUNCATE+return) and nextest (one test per
/// process, `on_release` is a plain DROP). The old `CLEANUP_RUNTIME.spawn`
/// in `Drop` was fire-and-forget and got cancelled at process exit,
/// leaking 100% of leased schemas under nextest.
pub struct LeasedSchema {
    /// The PgPool connected to this schema's search_path. Tests use this directly.
    pub pool: Arc<PgPool>,
    inner: Option<LeasedSchemaInner>,
}

impl LeasedSchema {
    /// Mark as poisoned — the schema will be DROPped on release instead of
    /// TRUNCATEd. Call this in tests that modify schema structure (DROP TABLE,
    /// ALTER, etc.) so the corrupted schema doesn't get reused.
    pub fn poison(&mut self) {
        if let Some(inner) = self.inner.as_mut() {
            inner.poisoned.store(true, Ordering::SeqCst);
        }
    }
}

// No custom `Drop`: cleanup is driven by the janitor watching the pool's
// weak reference, registered at acquisition time (see `acquire_pooled_schema`).
// The `inner` field is kept only so `poison()` can reach the shared flag.

/// Shared background cleanup body for a leased/returned schema: connect an admin
/// pool, take the schema's connection lease, then TRUNCATE + re-seed (returning
/// the schema name to `SCHEMA_POOL`) or DROP it if poisoned/corrupted. Used by
/// both the `LeasedSchema` path and the deferred `prepare_shared_test_pool`
/// return path.
///
/// Returns [`CleanupOutcome::Retry`] when the lease cannot be taken: a
/// connection of the leased pool is still open, so the schema is still in use
/// and must be neither TRUNCATEd nor DROPped. The janitor re-queues the entry
/// for a later pass.
pub(crate) async fn cleanup_schema(
    database_url: String,
    schema_name: String,
    template_name: String,
    poisoned: bool,
) -> CleanupOutcome {
    // Serialize cleanup (see CLEANUP_SEMAPHORE docs) to bound peak lock usage.
    // The semaphore is a process-lifetime static and never closed.
    let Ok(_cleanup_permit) = Arc::clone(&CLEANUP_SEMAPHORE).acquire_owned().await else {
        eprintln!("schema pool: cleanup semaphore closed; skipping cleanup of {schema_name}");
        return CleanupOutcome::Done;
    };

    // Two connections: one that holds the session-level lease for the whole
    // cleanup, one for the TRUNCATE / DROP. The lease must stay on a distinct
    // session from the work, because the work runs through the pool.
    let admin_pool = tokio::time::timeout(
        Duration::from_secs(10),
        synapse_common::test_isolation::connect_pool_with_handshake_retry(&database_url, 2, Duration::from_secs(5)),
    )
    .await;

    let admin_pool = match admin_pool {
        Ok(Ok(pool)) => pool,
        _ => {
            eprintln!("schema pool: failed to connect admin pool for cleanup of {schema_name}; schema orphaned");
            return CleanupOutcome::Done;
        }
    };

    let mut lease_conn = match admin_pool.acquire().await {
        Ok(conn) => conn,
        Err(error) => {
            eprintln!("schema pool: failed to acquire the lease connection for {schema_name}: {error}");
            return CleanupOutcome::Done;
        }
    };
    match try_acquire_schema_lease(&mut lease_conn, &schema_name).await {
        Ok(true) => {}
        Ok(false) => return CleanupOutcome::Retry,
        Err(error) => {
            eprintln!("schema pool: failed to take the schema lease for {schema_name}: {error}");
            return CleanupOutcome::Done;
        }
    }

    // Parking is deferred until after the lease is released: a claiming process
    // takes the shared lease in `after_connect`, so a row published while this
    // session still held the exclusive lease would stall that process.
    let mut park_for_cross_process_reuse = false;
    let outcome = if poisoned {
        drop(drop_schema(&admin_pool, &schema_name).await);
        CleanupOutcome::Done
    } else {
        match truncate_and_reseed_schema(admin_pool.clone(), &database_url, &schema_name, &template_name).await {
            Ok(()) => {
                if db_schema_pool_enabled() {
                    park_for_cross_process_reuse = true;
                } else {
                    // Safety check passed — return schema name to pool for reuse
                    SCHEMA_POOL
                        .lock()
                        .await
                        .push(ParkedSchema { name: schema_name.clone(), parked_at: std::time::Instant::now() });
                }
                CleanupOutcome::Done
            }
            Err(error) => {
                eprintln!("schema pool: cleanup failed for {schema_name} ({error}); dropping schema");
                drop(drop_schema(&admin_pool, &schema_name).await);
                CleanupOutcome::Done
            }
        }
    };

    if let Err(error) = release_schema_lease(&mut lease_conn, &schema_name).await {
        eprintln!("schema pool: failed to release the schema lease for {schema_name}: {error}");
    }
    drop(lease_conn);

    if park_for_cross_process_reuse {
        let parked =
            park_schema_in_db_pool(&admin_pool, &schema_name, &template_name, current_timestamp_millis()).await;
        if let Err(error) = parked {
            eprintln!("schema pool: {error}; dropping schema instead of parking it");
            drop(drop_schema(&admin_pool, &schema_name).await);
        }
    }

    admin_pool.close().await;
    outcome
}

/// How long the exit path waits for the schema's own connections to disappear.
///
/// The pool is dropped microseconds before the exit drain runs, but PostgreSQL
/// releases its session-scoped shared leases only once it notices the closed
/// sockets. The janitor's release path handles that with a backoff + requeue;
/// the exit drain has no requeue, so the wait has to happen here — otherwise
/// every nextest process would drop the very schema it just finished using.
///
/// The backoff sleeps the drain thread rather than using `tokio::time::sleep`:
/// the retry loop lives outside the runtime (see `on_exit` below), so each
/// attempt is one whole blocking cleanup pass.
pub(crate) const EXIT_PARK_ATTEMPTS: usize = 10;
pub(crate) const EXIT_PARK_BACKOFF: Duration = Duration::from_millis(100);

/// Run one [`cleanup_schema`] pass on the janitor's blocking path.
///
/// The future is built on the driving thread rather than here: this `async fn`
/// awaits nested `async fn`s that take `&Pool<Postgres>` / `&mut PgConnection` /
/// `&str`, and handing that future to a `Send`-bounded bridge makes rustc prove
/// `Send` under a higher-ranked binder, which fails with "`Send` is not general
/// enough". See [`run_cleanup_blocking_outcome_lazy`].
pub(crate) fn run_schema_cleanup_blocking(
    database_url: String,
    schema_name: String,
    template_name: String,
) -> CleanupOutcome {
    run_cleanup_blocking_outcome_lazy(move || async move {
        cleanup_schema(database_url, schema_name, template_name, false).await
    })
}

/// Cleanup strategy for a schema that may be reused across tests — and, under
/// nextest, across *processes*.
///
/// * `on_release`: a poisoned schema is dropped (lease-guarded); otherwise it is
///   TRUNCATEd + re-seeded and its name is parked in whichever pool fits the
///   runner (`SCHEMA_POOL` under `cargo test`, the shared table under nextest).
/// * `on_exit`: under nextest this runs the *same* park — the exit drain fires
///   right after the single test of the process, so dropping here would throw
///   away exactly the schema cross-process reuse exists to keep. The drain
///   ignores [`CleanupOutcome::Retry`], so a schema still leased at exit is
///   dropped instead of parked. Under `cargo test` it stays a plain DROP: the
///   process-local pool dies with the process.
///
/// Both paths are lease-guarded: releasing the outer `Arc<PgPool>` is not proof
/// the schema is free, because services can keep only an inner `PgPool` clone.
pub(crate) fn pooled_schema_cleanup(
    database_url: &str,
    schema_name: &str,
    template_name: &str,
    poisoned: Arc<AtomicBool>,
) -> SchemaCleanup {
    let on_release: CleanupFn = {
        let db = database_url.to_string();
        let sn = schema_name.to_string();
        let tn = template_name.to_string();
        let poisoned = poisoned.clone();
        Box::new(move || {
            if poisoned.load(Ordering::SeqCst) {
                return drop_schema_if_unleased_blocking(&db, &sn);
            }
            let db = db.clone();
            let sn = sn.clone();
            let tn = tn.clone();
            run_schema_cleanup_blocking(db, sn, tn)
        })
    };

    let on_exit: CleanupFn = if db_schema_pool_enabled() {
        let db = database_url.to_string();
        let sn = schema_name.to_string();
        let tn = template_name.to_string();
        Box::new(move || {
            if poisoned.load(Ordering::SeqCst) {
                drop_schema_blocking(&db, &sn);
                return CleanupOutcome::Done;
            }
            let (cleanup_db, cleanup_sn, cleanup_tn) = (db.clone(), sn.clone(), tn.clone());
            let mut outcome = CleanupOutcome::Retry;
            for attempt in 1..=EXIT_PARK_ATTEMPTS {
                let (attempt_db, attempt_sn, attempt_tn) = (cleanup_db.clone(), cleanup_sn.clone(), cleanup_tn.clone());
                outcome = run_schema_cleanup_blocking(attempt_db, attempt_sn, attempt_tn);
                if outcome == CleanupOutcome::Done {
                    break;
                }
                if attempt < EXIT_PARK_ATTEMPTS {
                    std::thread::sleep(EXIT_PARK_BACKOFF);
                }
            }

            if outcome == CleanupOutcome::Retry {
                eprintln!("schema pool: {sn} is still leased at exit; dropping it instead of parking");
                drop_schema_blocking(&db, &sn);
            }
            CleanupOutcome::Done
        })
    } else {
        drop_schema_cleanup(database_url, schema_name)
    };

    SchemaCleanup::release_or_exit(on_release, on_exit)
}

/// Register a schema returned by `prepare_shared_test_pool` for deferred return.
/// The janitor watches the pool's `Weak` and runs [`pooled_schema_cleanup`] once
/// the last `Arc<PgPool>` is released.
pub(crate) fn register_pending_schema_return(
    pool: &Arc<PgPool>,
    schema_name: &str,
    template_name: &str,
    database_url: &str,
) {
    ensure_schema_pool_exit_drain(database_url);
    ensure_schema_pool_idle_reclaimer(database_url);
    let cleanup = pooled_schema_cleanup(database_url, schema_name, template_name, Arc::new(AtomicBool::new(false)));
    register_schema_cleanup(pool, schema_name, cleanup);
}

/// Install a one-time process-exit drain for `SCHEMA_POOL`.
///
/// Schemas parked back in `SCHEMA_POOL` are *names only* — they have no live
/// `PgPool`, so the janitor's weak-reference watch cannot see them. Without an
/// exit hook, a `cargo test` run ending with reusable schemas parked in the pool
/// would leak them. The janitor runs this callback after every pending cleanup
/// at process exit. Under nextest the per-schema `on_exit` path parks schemas in
/// the cross-process pool instead of `SCHEMA_POOL`, so this drain only ever sees
/// entries from the `cargo test` path.
pub(crate) fn ensure_schema_pool_exit_drain(database_url: &str) {
    SCHEMA_POOL_EXIT_DRAIN_ONCE.call_once(|| {
        let database_url = database_url.to_string();
        register_exit_callback(Box::new(move || {
            let names: Vec<String> = match SCHEMA_POOL.try_lock() {
                Ok(mut guard) => std::mem::take(&mut *guard).into_iter().map(|parked| parked.name).collect(),
                // Another thread is mid-TRUNCATE; the schema will be returned
                // and dropped by that path, or by the next run's cleanup.
                Err(_) => Vec::new(),
            };
            if names.is_empty() {
                return CleanupOutcome::Done;
            }
            eprintln!("schema pool: dropping {} parked reusable schema(s) at exit", names.len());
            for name in &names {
                drop_schema_blocking(&database_url, name);
            }
            CleanupOutcome::Done
        }));
    });
}

/// Install the one-time idle-TTL sweeper for `SCHEMA_POOL`.
///
/// The pool exists to bridge the gap between two tests in the *same* process.
/// A `cargo test` run that parks a schema and then spends minutes elsewhere
/// would otherwise hold that schema (≈255 tables) until the process ends, and
/// the exit drain cannot help — it only runs when the process is already
/// leaving. So a single background thread drops names parked for at least
/// [`SCHEMA_POOL_IDLE_TTL`] every [`SCHEMA_POOL_SWEEP_INTERVAL`].
///
/// A plain OS thread, not a `tokio` task: the sweeper must outlive the
/// short-lived per-test runtimes, must not keep any of them alive, and must
/// work even when no runtime is entered. It is detached and dies with the
/// process. Under nextest nothing is ever parked (`on_release` is a plain DROP,
/// see [`SchemaCleanup::release_or_exit_drop`]), so the thread is not started.
pub(crate) fn ensure_schema_pool_idle_reclaimer(database_url: &str) {
    if running_under_nextest() {
        return;
    }
    SCHEMA_POOL_IDLE_RECLAIMER_ONCE.call_once(|| {
        let database_url = database_url.to_string();
        let spawned = std::thread::Builder::new().name("schema-pool-idle-reclaimer".to_string()).spawn(move || loop {
            std::thread::sleep(SCHEMA_POOL_SWEEP_INTERVAL);
            sweep_idle_parked_schemas(&database_url, std::time::Instant::now(), SCHEMA_POOL_IDLE_TTL);
        });
        if let Err(error) = spawned {
            // Not fatal: the exit drain still cleans up, so the cost of a
            // failed spawn is schema retention until the process exits.
            eprintln!(
                "schema pool: could not start the idle reclaimer thread ({error}); \
                 parked names will now only be dropped at process exit"
            );
        }
    });
}

/// One sweep of `SCHEMA_POOL`: DROP every name parked for at least `ttl`, and
/// report how many were dropped.
///
/// Split out from the reclaimer thread so the sweep and its test run the *same*
/// code — a test of [`take_expired`] alone would only prove the predicate, not
/// that expired names actually leave the database. `try_lock` is deliberate: a
/// test mid-park/mid-pop is not a reason to block the sweeper, and the name it
/// is holding is either already out of the pool (so this sweep cannot see it)
/// or still in it (so the next sweep catches it).
pub(crate) fn sweep_idle_parked_schemas(database_url: &str, now: std::time::Instant, ttl: Duration) -> usize {
    let expired = match SCHEMA_POOL.try_lock() {
        Ok(mut guard) => take_expired(&mut guard, now, ttl),
        Err(_) => return 0,
    };
    if expired.is_empty() {
        return 0;
    }
    eprintln!("schema pool: idle reclaimer dropping {} schema(s) parked for at least {ttl:?}", expired.len());
    for name in &expired {
        drop_schema_blocking(database_url, name);
    }
    expired.len()
}

/// Acquire a schema from the pool. Fast path: claim a pre-TRUNCATEd schema name
/// (`SCHEMA_POOL` inside one process, the shared table across nextest processes)
/// and create a fresh pool for it. Slow path: clone a new schema from the
/// template (first N tests only, where N = parallelism).
///
/// The returned `LeasedSchema` auto-cleans on Drop — no explicit release needed.
/// Tests using `TestContext` get this automatically; no test code changes required.
pub async fn acquire_pooled_schema() -> Result<LeasedSchema, String> {
    #[cfg(test)]
    crate::test_exit_hook::ensure();
    let database_url = resolve_test_database_url().await?;
    // A cloned database is never reused, so `poison()` has nothing to mark.
    if db_isolation::enabled() {
        let pool = db_isolation::prepare_pool(&database_url).await?;
        return Ok(LeasedSchema { pool, inner: None });
    }
    let template_name = get_template_schema_name(&database_url).await?;

    // Fast path: reuse a TRUNCATEd schema (process-local `SCHEMA_POOL` under
    // `cargo test`, the shared table under nextest). Pooled schemas were already
    // validated by `truncate_and_reseed_schema`; skipping the COUNT here removes
    // the pg_catalog query that used to take 1.6-8 s under parallel load (the #1
    // source of slow-statement warnings). Only the name travels from here on.
    if let Some(claimed) = take_reusable_schema_name(&database_url, &template_name).await {
        let ClaimedSchema { name: schema_name, lease_guard } = claimed;
        let connected = create_pool_for_schema(&database_url, &schema_name).await;
        if let Some(admin_pool) = lease_guard {
            admin_pool.close().await;
        }
        let pool = connected?;
        let poisoned = Arc::new(AtomicBool::new(false));
        register_schema_cleanup(
            &pool,
            &schema_name,
            pooled_schema_cleanup(&database_url, &schema_name, &template_name, poisoned.clone()),
        );
        ensure_schema_pool_exit_drain(&database_url);
        return Ok(LeasedSchema { pool, inner: Some(LeasedSchemaInner { poisoned }) });
    }

    // Slow path: clone a new schema from the template
    let _permit = SHARED_CLONE_SEMAPHORE.acquire().await.map_err(|_| "shared clone semaphore closed".to_string())?;
    let (pool, schema_name) = clone_schema_from_template(&database_url, &template_name).await?;
    drop(_permit);

    let poisoned = Arc::new(AtomicBool::new(false));
    register_schema_cleanup(
        &pool,
        &schema_name,
        pooled_schema_cleanup(&database_url, &schema_name, &template_name, poisoned.clone()),
    );
    ensure_schema_pool_exit_drain(&database_url);

    Ok(LeasedSchema { pool, inner: Some(LeasedSchemaInner { poisoned }) })
}
