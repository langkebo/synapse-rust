use super::*;

// ============================================================================
// Cross-process schema pool (nextest)
// ============================================================================
//
// `SCHEMA_POOL` above is process-local, which makes it useless under
// cargo-nextest: there is exactly one test case per process, so a schema is
// TRUNCATEd and parked by a process that is already exiting, and the next test
// runs in a different process that cannot see the name. Every nextest test
// therefore paid the full template clone (measured 2026-10-23: mean 5.21 s per
// case, 87 % of the whole gate's wall time).
//
// This pool moves the parked *names* into a dedicated bookkeeping schema
// (`_synapse_test_pool.parked_schemas`), which every test process shares. The
// schema is deliberately outside `public`: template rebuilds run
// `DROP SCHEMA public CASCADE`, which would otherwise take the pool with it.
//   * park  — after TRUNCATE + re-seed, `INSERT ... ON CONFLICT DO UPDATE`;
//   * claim — `DELETE ... WHERE ctid = (SELECT ctid ... FOR UPDATE SKIP LOCKED)
//             RETURNING schema_name`, atomic across processes, so two concurrent
//             tests can never be handed the same schema;
//   * reap  — rows older than [`DB_SCHEMA_POOL_TTL`] are deleted and their
//             schema DROPped, so an interrupted run cannot accumulate schemas.
//
// The table is created lazily under an advisory-xact lock instead of by a
// migration: migrations are the *production* schema, and a test-only table has
// no business there. The template fingerprint hashes the migrations directory,
// so creating this table cannot invalidate the cached template.
//
// Rows are namespaced by `template_name`, which embeds the migration revision
// and fingerprint, so two worktrees never hand each other schemas built from a
// different baseline.

/// How long a schema may sit in the cross-process pool before it is dropped.
/// Stays well below `test_schema_orphans::ORPHAN_SCHEMA_MIN_AGE` (600 s) so the
/// orphan guard never races the pool over the same schema.
pub(crate) const DB_SCHEMA_POOL_TTL: Duration = Duration::from_secs(120);
/// Advisory-lock key guarding lazy creation of [`DB_SCHEMA_POOL_TABLE`].
pub(crate) const DB_SCHEMA_POOL_ADVISORY_KEY: i64 = 9_732_001_001;
/// Name of the shared pool table. Fully qualified at every use site; admin
/// connections do not set `search_path`. Defined in `synapse-common` because
/// the orphan guard has to recognise parked schemas too.
pub(crate) const DB_SCHEMA_POOL_TABLE: &str = synapse_common::test_schema_orphans::PARKED_SCHEMA_TABLE;
/// Schema holding [`DB_SCHEMA_POOL_TABLE`]. Not `public`: template rebuilds run
/// `DROP SCHEMA public CASCADE`, which would destroy the parked rows.
pub(crate) const DB_SCHEMA_POOL_NAMESPACE: &str = synapse_common::test_schema_orphans::PARKED_SCHEMA_NAMESPACE;
/// Per-process cache of "the pool table exists".
///
/// Deliberately *not* a `OnceCell`: the pool lives in its own schema, which only
/// this module creates — but a stale database, a manual `DROP`, or a cleanup
/// script can still remove it, and "the table exists" is then a fact that must
/// be re-established. An `AtomicBool` can be cleared when an operation observes
/// the table gone (see [`is_pool_storage_gone`]).
pub(crate) static DB_POOL_TABLE_READY: AtomicBool = AtomicBool::new(false);

/// SQLSTATE `42P01` — `undefined_table`, or `3F000` — `invalid_schema_name`.
///
/// Both mean "the pool table (or the schema holding it) was removed under us".
pub(crate) fn is_pool_storage_gone(error: &sqlx::Error) -> bool {
    error.as_database_error().and_then(|error| error.code()).is_some_and(|code| code == "42P01" || code == "3F000")
}

/// True when the cross-process pool is the right place to park a schema.
///
/// Only under nextest: a single `cargo test` process gets the cheaper
/// process-local `SCHEMA_POOL` and must not pay a database round trip per test.
pub(crate) fn db_schema_pool_enabled() -> bool {
    running_under_nextest() && test_schema_pool_reuse_enabled()
}

/// A short-lived admin pool for the pool table (claims, parks, reaps).
///
/// Not cached: each nextest process claims once or twice and exits, so a
/// module-level pool would mostly sit idle and would have to be tied to a
/// runtime that dies with the test.
pub(crate) async fn connect_schema_pool_admin(database_url: &str) -> Result<PgPool, String> {
    tokio::time::timeout(
        configured_test_pool_connect_timeout(),
        synapse_common::test_isolation::connect_pool_with_handshake_retry(database_url, 2, Duration::from_secs(5)),
    )
    .await
    .map_err(|_| "timed out connecting to the cross-process schema pool table".to_string())?
    .map_err(|error| format!("failed to connect to the cross-process schema pool table: {error}"))
}

/// Create [`DB_SCHEMA_POOL_TABLE`] once per process.
///
/// `CREATE TABLE IF NOT EXISTS` is not atomic against a concurrent creator (the
/// loser dies on `pg_type_typname_nsp_index`), and nextest runs several test
/// processes at once, so creation is serialized by an advisory transaction lock.
/// A failure is not cached: the flag is only set after the commit succeeds.
pub(crate) async fn ensure_db_schema_pool_table(pool: &PgPool) -> Result<(), String> {
    if DB_POOL_TABLE_READY.load(Ordering::SeqCst) {
        return Ok(());
    }
    let mut tx = pool.begin().await.map_err(|error| format!("could not begin pool-table creation: {error}"))?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(DB_SCHEMA_POOL_ADVISORY_KEY)
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("could not serialize pool-table creation: {error}"))?;
    // Both statements run inside the advisory-locked transaction, and this is
    // the only code that touches the bookkeeping schema, so the `IF NOT EXISTS`
    // checks cannot lose a race with themselves.
    sqlx::raw_sql(safe(format!(
        "CREATE SCHEMA IF NOT EXISTS {DB_SCHEMA_POOL_NAMESPACE}; \
         CREATE TABLE IF NOT EXISTS {DB_SCHEMA_POOL_TABLE} (\
             schema_name TEXT PRIMARY KEY, \
             template_name TEXT NOT NULL, \
             parked_ts BIGINT NOT NULL)"
    )))
    .execute(&mut *tx)
    .await
    .map_err(|error| format!("could not create {DB_SCHEMA_POOL_TABLE}: {error}"))?;
    tx.commit().await.map_err(|error| format!("could not commit pool-table creation: {error}"))?;
    DB_POOL_TABLE_READY.store(true, Ordering::SeqCst);
    Ok(())
}

/// Forget the cached "table exists" answer so the next call recreates it.
pub(crate) fn forget_db_schema_pool_table() {
    DB_POOL_TABLE_READY.store(false, Ordering::SeqCst);
}

/// Publish `schema_name` as reusable for every other test process.
///
/// `parked_ts` is injected (rather than read here) so the tests can park a
/// back-dated entry and drive the reaper through its real code path.
///
/// A missing table is retried once: the bookkeeping schema can be removed
/// between the readiness check and the `INSERT` (a manual `DROP`, a cleanup
/// script), and the retry rebuilds it instead of failing a passing test.
pub(crate) async fn park_schema_in_db_pool(
    pool: &PgPool,
    schema_name: &str,
    template_name: &str,
    parked_ts: i64,
) -> Result<(), String> {
    ensure_db_schema_pool_table(pool).await?;
    match insert_parked_schema(pool, schema_name, template_name, parked_ts).await {
        Ok(()) => Ok(()),
        Err(error) if is_pool_storage_gone(&error) => {
            forget_db_schema_pool_table();
            ensure_db_schema_pool_table(pool).await?;
            insert_parked_schema(pool, schema_name, template_name, parked_ts)
                .await
                .map_err(|error| format!("could not park {schema_name} in the cross-process schema pool: {error}"))
        }
        Err(error) => Err(format!("could not park {schema_name} in the cross-process schema pool: {error}")),
    }
}

pub(crate) async fn insert_parked_schema(
    pool: &PgPool,
    schema_name: &str,
    template_name: &str,
    parked_ts: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(safe(format!(
        "INSERT INTO {DB_SCHEMA_POOL_TABLE} (schema_name, template_name, parked_ts) VALUES ($1, $2, $3) \
         ON CONFLICT (schema_name) DO UPDATE \
         SET template_name = EXCLUDED.template_name, parked_ts = EXCLUDED.parked_ts"
    )))
    .bind(schema_name)
    .bind(template_name)
    .bind(parked_ts)
    .execute(pool)
    .await
    .map(|_| ())
}

/// Take one reusable schema of `template_name` out of the shared pool.
///
/// A row can outlive its schema (interrupted run, a reap in another process, the
/// orphan guard), and `create_pool_for_schema` hard-fails on a schema that does
/// not exist, so every claimed name is verified before it is handed out. The
/// `DELETE ... RETURNING` both removes the row and makes the claim atomic: a
/// stale row is consumed, not skipped, so the loop always makes progress and
/// cannot spin on the same entry.
pub(crate) async fn claim_schema_from_db_pool(pool: &PgPool, template_name: &str) -> Result<Option<String>, String> {
    ensure_db_schema_pool_table(pool).await?;
    for _ in 0..8 {
        let claimed = match delete_one_pooled_schema(pool, template_name).await {
            Ok(claimed) => claimed,
            Err(error) if is_pool_storage_gone(&error) => {
                forget_db_schema_pool_table();
                ensure_db_schema_pool_table(pool).await?;
                delete_one_pooled_schema(pool, template_name)
                    .await
                    .map_err(|error| format!("could not claim a schema from the cross-process pool: {error}"))?
            }
            Err(error) => {
                return Err(format!("could not claim a schema from the cross-process pool: {error}"));
            }
        };
        let Some(schema_name) = claimed else {
            return Ok(None);
        };
        let exists: Option<String> = sqlx::query_scalar!("SELECT to_regnamespace($1)::text", &schema_name)
            .fetch_one(pool)
            .await
            .map_err(|error| format!("could not verify claimed schema {schema_name}: {error}"))?;
        if exists.is_some() {
            return Ok(Some(schema_name));
        }
        eprintln!("schema pool: discarding cross-process pool entry {schema_name} (schema no longer exists)");
    }
    Ok(None)
}

pub(crate) async fn delete_one_pooled_schema(
    pool: &PgPool,
    template_name: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(safe(format!(
        "DELETE FROM {DB_SCHEMA_POOL_TABLE} \
         WHERE ctid = (SELECT ctid FROM {DB_SCHEMA_POOL_TABLE} \
                       WHERE template_name = $1 ORDER BY parked_ts LIMIT 1 FOR UPDATE SKIP LOCKED) \
         RETURNING schema_name"
    )))
    .bind(template_name)
    .fetch_optional(pool)
    .await
}

/// Drop every pooled schema parked for at least `ttl`, returning how many.
///
/// DROP is unconditional: the row was removed by the same atomic statement, so
/// no other process can be holding the schema (and a lease held by a dying
/// process must not turn into a leak).
pub(crate) async fn reap_expired_db_pool_entries(pool: &PgPool, now_ts: i64, ttl: Duration) -> Result<usize, String> {
    ensure_db_schema_pool_table(pool).await?;
    let cutoff = now_ts.saturating_sub(i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX));
    let expired = match delete_expired_pooled_schemas(pool, cutoff).await {
        Ok(expired) => expired,
        Err(error) if is_pool_storage_gone(&error) => {
            forget_db_schema_pool_table();
            ensure_db_schema_pool_table(pool).await?;
            delete_expired_pooled_schemas(pool, cutoff)
                .await
                .map_err(|error| format!("could not reap expired cross-process pool entries: {error}"))?
        }
        Err(error) => {
            return Err(format!("could not reap expired cross-process pool entries: {error}"));
        }
    };
    if !expired.is_empty() {
        eprintln!("schema pool: dropping {} schema(s) parked for at least {ttl:?}", expired.len());
    }
    for schema_name in &expired {
        drop(drop_schema(pool, schema_name).await);
    }
    Ok(expired.len())
}

pub(crate) async fn delete_expired_pooled_schemas(pool: &PgPool, cutoff: i64) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(safe(format!("DELETE FROM {DB_SCHEMA_POOL_TABLE} WHERE parked_ts < $1 RETURNING schema_name")))
        .bind(cutoff)
        .fetch_all(pool)
        .await
}

/// A schema name taken out of a pool, plus the admin connection that protects
/// it until the test pool is up.
///
/// Under nextest the name comes from a row the claim already deleted, so between
/// that `DELETE` and the test pool's first `after_connect` the schema is neither
/// parked nor leased — exactly what `test_schema_orphans` treats as an orphan,
/// and a reused schema's name-derived age passed `ORPHAN_SCHEMA_MIN_AGE` long
/// ago. A shared lease (compatible with the `after_connect` shared leases) closes
/// that window: once the test pool holds its own, closing the admin pool hands
/// the schema over without a gap.
pub(crate) struct ClaimedSchema {
    pub(crate) name: String,
    pub(crate) lease_guard: Option<PgPool>,
}

/// Take a shared lease on `schema_name` and return the connection to the pool.
///
/// Session-scoped, so the lock survives the hand-back and lasts until the pool's
/// connection is closed.
pub(crate) async fn hold_schema_lease(pool: &PgPool, schema_name: &str) -> Result<(), String> {
    let mut conn = pool.acquire().await.map_err(|error| format!("could not acquire an admin connection: {error}"))?;
    attach_schema_lease(&mut conn, schema_name)
        .await
        .map_err(|error| format!("could not take the shared lease on {schema_name}: {error}"))
}

/// Claim a reusable schema for `template_name`, or `None` when no pool has one.
///
/// The single entry point both acquisition paths use, so the process-local and
/// the cross-process pools cannot drift apart (and a change to the "which pool"
/// decision applies to both). The caller must drop [`ClaimedSchema::lease_guard`]
/// — closing the admin pool — only after the test pool is connected.
pub(crate) async fn take_reusable_schema_name(database_url: &str, template_name: &str) -> Option<ClaimedSchema> {
    if !test_schema_pool_reuse_enabled() {
        return None;
    }
    if !db_schema_pool_enabled() {
        return SCHEMA_POOL.lock().await.pop().map(|parked| ClaimedSchema { name: parked.name, lease_guard: None });
    }
    let admin_pool = match connect_schema_pool_admin(database_url).await {
        Ok(pool) => pool,
        Err(error) => {
            eprintln!("schema pool: {error}; cloning a fresh schema instead");
            return None;
        }
    };
    if let Err(error) = reap_expired_db_pool_entries(&admin_pool, current_timestamp_millis(), DB_SCHEMA_POOL_TTL).await
    {
        eprintln!("schema pool: reaping expired cross-process entries failed: {error}");
    }
    let claimed = claim_schema_from_db_pool(&admin_pool, template_name).await;
    match claimed {
        Ok(Some(name)) => {
            if let Err(error) = hold_schema_lease(&admin_pool, &name).await {
                // Handing out a schema no lease protects would let the orphan
                // guard drop it under the test's feet; a fresh clone is safe.
                eprintln!("schema pool: {error}; cloning a fresh schema instead");
                drop(drop_schema(&admin_pool, &name).await);
                admin_pool.close().await;
                return None;
            }
            Some(ClaimedSchema { name, lease_guard: Some(admin_pool) })
        }
        Ok(None) => {
            admin_pool.close().await;
            None
        }
        Err(error) => {
            eprintln!("schema pool: {error}; cloning a fresh schema instead");
            admin_pool.close().await;
            None
        }
    }
}
