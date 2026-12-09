use super::*;

/// DROP a schema entirely (CASCADE). Used when a schema is poisoned or
/// TRUNCATE cleanup fails, so corrupted schemas don't get reused.
pub(crate) async fn drop_schema(pool: &PgPool, schema_name: &str) -> Result<(), String> {
    sqlx::query(safe(format!("DROP SCHEMA IF EXISTS {schema_name} CASCADE")))
        .execute(pool)
        .await
        .map_err(|e| format!("DROP SCHEMA {schema_name} failed: {e}"))?;
    Ok(())
}

/// See [`prepare_empty_isolated_test_pool`].
pub async fn prepare_empty_isolated_test_pool() -> Result<Arc<PgPool>, String> {
    let database_url = resolve_test_database_url().await?;
    let schema_name = next_test_schema_name();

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
    register_schema_cleanup(&pool, &schema_name, SchemaCleanup::drop_only(&database_url, &schema_name));
    Ok(pool)
}

/// See [`resolve_test_database_url`].
pub async fn resolve_test_database_url() -> Result<String, String> {
    // Fast path: the URL was already resolved earlier in this process. This is
    // the crux of the P0-1 gate-drift fix — every DB-backed test used to build
    // a probe pool (and immediately drop it) to re-confirm which candidate URL
    // was reachable. With thousands of tests under `--test-threads=N` this once-
    // per-test churn hammered the server's connection limit and Windows/churn
    // collisions surfaced as spurious `PoolTimedOut` ("Operation timed out").
    // Resolving once per process and reusing the URL eliminates that churn.
    if let Some(cached) = RESOLVED_TEST_DB_URL.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref() {
        return Ok(cached.clone());
    }

    let mut errors = Vec::new();
    let connect_timeout = configured_test_pool_connect_timeout();

    for database_url in candidate_database_urls() {
        let mut last_error = None;

        for attempt in 1..=PROBE_ATTEMPTS {
            // Probe with an explicit acquire timeout (30s, see
            // `configured_test_pool_connect_timeout`) so a slow-to-accept server
            // does not overrun the test harness. The 5s default was too tight and
            // contributed to the same P0-1 flap.
            let connect_future =
                PgPoolOptions::new().max_connections(1).acquire_timeout(Duration::from_secs(30)).connect(&database_url);

            match tokio::time::timeout(connect_timeout, connect_future).await {
                Err(_) => {
                    last_error = Some(format!("{database_url} -> connect timed out after {connect_timeout:?}"));
                    break;
                }
                Ok(Ok(pool)) => {
                    drop(pool);
                    synapse_common::test_schema_orphans::run_orphan_guard(&database_url).await?;
                    let url = database_url.clone();
                    *RESOLVED_TEST_DB_URL.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(url.clone());
                    return Ok(url);
                }
                Ok(Err(error)) => {
                    let message = error.to_string();
                    let transient = is_transient_probe_error(&message);
                    last_error = Some(format!("{database_url} -> {message}"));

                    if !transient || attempt == PROBE_ATTEMPTS {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
                }
            }
        }

        if let Some(error) = last_error {
            errors.push(error);
        }
    }

    Err(format!("failed to connect to any configured test database: {}", errors.join(" | ")))
}

/// How many fresh connections [`resolve_test_database_url`] will open for one
/// candidate URL before giving up.
pub(crate) const PROBE_ATTEMPTS: u32 = 3;

/// Transport-level probe flake worth one more fresh connection.
///
/// A full gate runs ~10k short-lived test processes, each opening its own probe
/// connection. Under that churn sqlx occasionally reads a NUL byte while
/// reading the server's greeting (`unknown message type: '\0'`) — measured on
/// `/tmp/full_gate4.log`, where `api_space_routes_tests::test_create_space_route_rejects_non_creator_for_foreign_room`
/// lost its only probe to it and the whole process failed before any test body
/// ran. The connection never existed, so retrying it says nothing about the
/// database being reachable: a genuinely unreachable / misconfigured URL still
/// fails after all attempts.
pub(crate) fn is_transient_probe_error(message: &str) -> bool {
    message.contains("unknown message type") || message.contains("connection closed")
}

pub(crate) fn candidate_database_urls() -> Vec<String> {
    let mut urls = Vec::new();

    for key in ["TEST_DATABASE_URL", "DATABASE_URL"] {
        if let Ok(value) = std::env::var(key) {
            if !urls.iter().any(|existing| existing == &value) {
                urls.push(value);
            }
        }
    }

    // Test-DB fallback convention — asserted by
    // `tests/unit/test_db_url_convention_tests.rs`, so keep every copy in sync:
    //   * port `5432`: what CI exports, what the dev compose override publishes
    //     (`${DB_EXPOSE_PORT:-5432}:5432`) and what `init_test_public_schema.sh`
    //     defaults to;
    //   * `synapse_test` only, never the application database — a harness that
    //     silently falls back to the database under test turns a configuration
    //     mistake into data loss;
    //   * no `15432`: a dead host-forward from an older compose file. Nothing
    //     listens there, so probing it first cost a connect timeout in every
    //     DB-backed test process before falling through (H-12).
    // Fail closed under CI: a wrong TEST_DATABASE_URL must not be papered over by the
    // hard-coded localhost fallback. See synapse_common::test_isolation::test_db_fallback_allowed.
    if !synapse_common::test_isolation::test_db_fallback_allowed() {
        return urls;
    }
    for fallback in [
        "postgresql://synapse:synapse@localhost:5432/synapse_test",
        "postgresql://synapse:secret@localhost:5432/synapse_test",
    ] {
        let fallback = fallback.to_string();
        if !urls.iter().any(|existing| existing == &fallback) {
            urls.push(fallback);
        }
    }

    urls
}

pub(crate) fn next_test_schema_name() -> String {
    synapse_common::test_schema_orphans::next_stamped_schema_name()
}
pub(crate) async fn ensure_test_schema_contract(pool: &Arc<PgPool>) -> Result<(), String> {
    sqlx::raw_sql(ensure_test_schema_contract_sql())
        .execute(&**pool)
        .await
        .map_err(|error| format!("failed to ensure test schema contract: {error}"))?;

    Ok(())
}

pub(crate) fn ensure_test_schema_contract_sql() -> &'static str {
    // Shared with `scripts/test_db_template.sh`, which applies the same file when
    // building the database template: one text, two consumers, no drift.
    include_str!("../../test-support/test_schema_contract.sql")
}
