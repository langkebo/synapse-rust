use super::*;

/// See [`prepare_isolated_test_pool`].
pub async fn prepare_isolated_test_pool() -> Result<Arc<PgPool>, String> {
    #[cfg(test)]
    crate::test_exit_hook::ensure();
    let database_url = resolve_test_database_url().await?;
    if db_isolation::enabled() {
        return db_isolation::prepare_pool(&database_url).await;
    }
    let schema_name = next_test_schema_name();

    // Cleanup is owned by the shared janitor (`synapse_common::test_schema_guard`):
    // it watchers the pool's weak reference and drops the schema once the last
    // `Arc<PgPool>` is released, with an atexit join as the deterministic
    // backstop. No process-local sweep is needed — the old
    // `schedule_pending_schema_cleanup()` only ran on the *next* acquisition,
    // which never happens under nextest (one test per process), so every isolated
    // schema leaked until a manual cleanup. That structural defect produced the
    // 23,662 leftover schemas recorded in
    // docs/audit/P5_test_schema_accumulation_2026-09-12.md.
    let connect_timeout = configured_test_pool_connect_timeout();
    let admin_pool = connect_admin_pool(&database_url, connect_timeout).await?;

    sqlx::query(safe(format!("CREATE SCHEMA {schema_name}")))
        .execute(&admin_pool)
        .await
        .map_err(|error| format!("failed to create schema {schema_name}: {error}"))?;

    // Baseline extensions must live in `public` (see `synapse_common::test_extensions::PUBLIC_EXTENSIONS`).
    synapse_common::test_extensions::pin_public_extensions(&admin_pool).await;

    let search_path_sql = format!("SET search_path TO {schema_name}, public");
    let lease_schema = schema_name.clone();
    let pool = tokio::time::timeout(
        connect_timeout,
        PgPoolOptions::new()
            .max_connections(configured_test_pool_max_connections())
            .min_connections(configured_test_pool_min_connections())
            .acquire_timeout(configured_test_pool_acquire_timeout())
            .idle_timeout(Some(configured_test_pool_idle_timeout()))
            .max_lifetime(Some(configured_test_pool_max_lifetime()))
            .after_connect(move |connection, _meta| {
                let search_path_sql = search_path_sql.clone();
                let lease_schema = lease_schema.clone();
                Box::pin(async move {
                    sqlx::query(safe(search_path_sql)).execute(&mut *connection).await?;
                    attach_schema_lease(connection, &lease_schema).await?;
                    Ok(())
                })
            })
            .connect(&database_url),
    )
    .await
    .map_err(|_| format!("failed to connect isolated pool for {schema_name}: timed out after {connect_timeout:?}"))?
    .map_err(|error| format!("failed to connect isolated pool for {schema_name}: {error}"))?;

    let pool = Arc::new(pool);

    let init_timeout = configured_test_db_init_timeout();
    let report = tokio::time::timeout(
        init_timeout,
        DatabaseInitService::new(pool.clone())
            .with_mode(DatabaseInitMode::Strict)
            .with_migrations_dir(workspace_migrations_dir())
            .initialize(),
    )
    .await
    .map_err(|_| format!("database initialization timed out after {:?} for {schema_name}", init_timeout))?
    .map_err(|error| format!("strict migration initialization failed for {schema_name}: {error}"))?;

    if !report.is_success {
        return Err(format!(
            "strict migration initialization reported errors for {schema_name}: {}",
            report.errors.join(" | ")
        ));
    }

    ensure_test_schema_contract(&pool).await?;

    // Register for DROP (not TRUNCATE-and-reuse) once the last Arc is released.
    //
    // This schema was built by replaying every migration into it, not by cloning
    // the template, so `truncate_and_reseed_schema` (which TRUNCATEs every
    // template table and re-seeds the baseline) is not a safe way to reset it.
    // Dropping is the correctly-bounded lifetime for a schema this expensive —
    // the leak was never the *cost*, it was that nothing ever removed them.
    //
    // The shared janitor guarantees the DROP fires on pool release AND at process
    // exit (the atexit backstop), which is exactly what the old process-local
    // `PENDING_SCHEMA_RETURNS` sweep could not do under nextest.
    register_schema_cleanup(&pool, &schema_name, SchemaCleanup::drop_only(&database_url, &schema_name));

    Ok(pool)
}

/// Returns a per-test pool with a fresh schema cloned from a pre-initialized template.
/// The template schema (with all migrations applied) is created once and cached.
/// Cloning tables from the template is ~100x faster than re-running all migrations.
/// Set TEST_ISOLATED_SCHEMAS=1 to force the old per-test migration behavior.
///
/// Note: For new code, prefer `acquire_pooled_schema()` which reuses TRUNCATEd
/// schemas across tests (15-20x faster than cloning on every call).
pub async fn prepare_shared_test_pool() -> Result<Arc<PgPool>, String> {
    #[cfg(test)]
    crate::test_exit_hook::ensure();
    let database_url = resolve_test_database_url().await?;
    if db_isolation::enabled() {
        return db_isolation::prepare_pool(&database_url).await;
    }
    let template = get_template_schema_name(&database_url).await?;

    if test_schema_pool_reuse_enabled() {
        ensure_schema_pool_exit_drain(&database_url);
        ensure_schema_pool_idle_reclaimer(&database_url);
        if let Some(claimed) = take_reusable_schema_name(&database_url, &template).await {
            let ClaimedSchema { name: schema_name, lease_guard } = claimed;
            let connected = create_pool_for_schema(&database_url, &schema_name).await;
            if let Some(admin_pool) = lease_guard {
                admin_pool.close().await;
            }
            let pool = connected?;
            register_pending_schema_return(&pool, &schema_name, &template, &database_url);
            return Ok(pool);
        }
    }

    // Clone template into a fresh per-test schema
    let _permit = SHARED_CLONE_SEMAPHORE.acquire().await.map_err(|_| "shared clone semaphore closed".to_string())?;
    let (pool, schema_name) = clone_schema_from_template(&database_url, &template).await?;
    if test_schema_pool_reuse_enabled() {
        register_pending_schema_return(&pool, &schema_name, &template, &database_url);
    }
    // Note: ensure_test_schema_contract is NOT called here — the template schema
    // already has all contract columns applied during init_template_schema(), and
    // CREATE TABLE LIKE ... INCLUDING ALL copies them to clones. Calling it again
    // was redundant (21 ALTER TABLE ADD COLUMN IF NOT EXISTS per test — pure waste).
    Ok(pool)
}
