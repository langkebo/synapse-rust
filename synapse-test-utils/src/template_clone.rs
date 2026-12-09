use super::*;

/// Clone the template schema into a fresh per-test schema and return the pool
/// plus the schema name. The schema name is needed by the pool's lease tracker
/// to TRUNCATE/DROP it later.
pub(crate) async fn clone_schema_from_template(
    database_url: &str,
    template_name: &str,
) -> Result<(Arc<PgPool>, String), String> {
    let schema_name = next_test_schema_name();
    let connect_timeout = configured_test_pool_connect_timeout();

    // Acquire read lock so init_template_schema (write lock) cannot run
    // concurrently. Multiple clones can run concurrently (shared read lock).
    let _read_guard = TEMPLATE_RW_LOCK.read().await;

    let admin_pool = tokio::time::timeout(
        connect_timeout,
        synapse_common::test_isolation::connect_pool_with_handshake_retry(database_url, 1, Duration::from_secs(5)),
    )
    .await
    .map_err(|_| "failed to connect admin pool for clone: timed out".to_string())?
    .map_err(|error| format!("failed to connect admin pool for clone: {error}"))?;

    // Clone through the shared implementation
    // (`synapse_common::test_isolation::clone_schema_from_template`).
    //
    // This module used to carry its own ~170-line clone (table LIKE + index
    // rename + seed copy + sequence copy + view recreation). It was the third
    // implementation of the same job and it silently diverged from the shared
    // one: it copied *no* foreign keys, no triggers and no functions, and it
    // swallowed every per-index and per-view error with `EXCEPTION WHEN OTHERS
    // THEN NULL`. The shared clone replays those objects and then verifies the
    // clone's object inventory against the template's, so an incomplete clone is
    // an immediate error instead of a later order-dependent test failure.
    //
    // The shared helper does not create the schema, so we do that (and pin the
    // session `search_path`) first, exactly like the storage and services
    // fixtures.
    //
    // `raw_sql` (simple protocol, no bind params) rather than three separate
    // formatted query calls: identifiers cannot be bound, and the
    // SQLx dynamic-ratio gate counts every non-macro query call as dynamic SQL.
    // One DDL block keeps this convergence from moving that ratchet at all.
    sqlx::raw_sql(safe(format!(
        r#"
        DO $do$
        BEGIN
            EXECUTE format('DROP SCHEMA IF EXISTS %I CASCADE', '{schema_name}');
            EXECUTE format('CREATE SCHEMA %I', '{schema_name}');
        END
        $do$;
        "#
    )))
    .execute(&admin_pool)
    .await
    .map_err(|error| format!("failed to create the clone schema {schema_name}: {error}"))?;
    sqlx::raw_sql(safe(format!(r#"SET search_path TO "{schema_name}", public"#)))
        .execute(&admin_pool)
        .await
        .map_err(|error| format!("failed to set search_path for {schema_name}: {error}"))?;

    // Pin the baseline extensions into `public` on EVERY clone, not only at
    // template build time. A template created before the pin existed still holds
    // e.g. pgcrypto's C functions inside the template schema — which is not on a
    // clone's `search_path`, so the extension's functions would be unreachable
    // from the clone. Relocating here is idempotent and self-heals any template
    // in that state without needing a rebuild.
    synapse_common::test_extensions::pin_public_extensions(&admin_pool).await;

    // `Only(SEED_REFERENCE_TABLES)` is this fixture's historical behaviour
    // written down: phase 1b copies the baseline's seeded reference rows and
    // nothing else. Behaviour is identical to `Everything` today (measured: the
    // template's only non-empty tables are exactly these), and the
    // `the_seed_allowlist_matches_what_the_baseline_seeds` guard keeps that true.
    synapse_common::test_isolation::clone_schema_from_template(
        &admin_pool,
        &schema_name,
        template_name,
        synapse_common::test_isolation::SeedSource::Only(synapse_common::test_isolation::SEED_REFERENCE_TABLES),
    )
    .await?;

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
            .connect(database_url),
    )
    .await
    .map_err(|_| format!("failed to connect cloned pool for {schema_name}: timed out"))?
    .map_err(|error| format!("failed to connect cloned pool for {schema_name}: {error}"))?;

    let pool = Arc::new(pool);
    // Note: ensure_test_schema_contract is NOT called here — the template schema
    // already has all contract columns applied (during init_template_schema), and
    // the shared clone's `LIKE ... INCLUDING ALL` table creation carries them into
    // the clone.
    Ok((pool, schema_name))
}
