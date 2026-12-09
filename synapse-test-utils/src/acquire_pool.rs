use super::*;

/// Create a fresh PgPool for an existing schema, setting search_path on connect.
/// Used when popping a schema name from the pool (the pool stores names only,
/// not PgPools, to avoid cross-runtime pool issues).
pub(crate) async fn create_pool_for_schema(database_url: &str, schema_name: &str) -> Result<Arc<PgPool>, String> {
    let search_path_sql = format!("SET search_path TO {schema_name}, public");
    let lease_schema = schema_name.to_string();
    let connect_timeout = configured_test_pool_connect_timeout();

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
    .map_err(|_| format!("failed to connect pooled schema {schema_name}: timed out after {connect_timeout:?}"))?
    .map_err(|error| format!("failed to connect pooled schema {schema_name}: {error}"))?;

    let pool = Arc::new(pool);
    ensure_schema_has_baseline(&pool, schema_name, database_url).await?;
    Ok(pool)
}

/// 断言"这个池真的能看见基线表"。
///
/// 2026-10-21 实测：本机 shell 里残留 `TEST_DATABASE_URL=…:55432/synapse_test`，那个端口上
/// 确实有个同名库、但 `public` 是 **0 表**。测试栈一路"成功"连上去，于是每个用例拿到一个
/// 空 schema：handler 报 `relation "users" does not exist` 的 **500**，看起来完全像应用 bug
/// （实际排查花了 20 分钟，最后靠 `psql` 数表才发现库是空的）。
///
/// "连上了"不等于"库是迁移过的"。这里是所有 schema 池的唯一出口，就在这一层喊出来，
/// 错误信息带上**脱敏后的**连接串，直接指向该跑哪条命令。
pub(crate) async fn ensure_schema_has_baseline(
    pool: &PgPool,
    schema_name: &str,
    database_url: &str,
) -> Result<(), String> {
    let probe: Option<String> = sqlx::query_scalar!("SELECT to_regclass('users')::text")
        .fetch_one(pool)
        .await
        .map_err(|error| format!("could not probe schema {schema_name} for the baseline table `users`: {error}"))?;

    if probe.is_some() {
        return Ok(());
    }

    Err(format!(
        "the test schema `{schema_name}` has no `users` table — this database was never migrated \
         (or the template it was cloned from is empty).\n  \
         database: {}\n  \
         fix: bash scripts/db_migrate.sh migrate   (or rebuild the template: \
         bash scripts/test_db_template.sh ensure)\n  \
         also check TEST_DATABASE_URL: it must point at the throwaway test database \
         (port 5432 by default). A stale value from an old worktree (e.g. port 55432) is the \
         classic cause — that database exists but is empty.",
        redact_db_url(database_url)
    ))
}

/// TRUNCATE all tables in the schema and re-seed reference/config tables from
/// the template. This is the fast cleanup path (~1-2s) that makes schemas
/// reusable across tests without re-cloning.
///
/// Corruption detection has two layers. [`ensure_schema_structure_matches_template`]
/// runs first and rejects a schema whose object inventory drifted from the
/// template — an injected `ALTER TABLE ... ADD CONSTRAINT`, an extra table, a
/// dropped trigger. Without it those survive the TRUNCATE and are handed to the
/// next test (measured: a `CHECK (false)` on `refresh_tokens` leaked across
/// processes and failed six unrelated registration/voice/third-party tests).
/// The TRUNCATE statement is then built from the template's cached table names,
/// so a dropped table fails with "relation does not exist" — both errors are
/// caught by the caller and the schema is DROPped instead of pooled.
///
/// Uses cached template table names (populated once per process) to avoid
/// re-reading pg_tables for the TRUNCATE list on every cleanup cycle.
pub(crate) async fn truncate_and_reseed_schema(
    admin_pool: PgPool,
    database_url: &str,
    schema_name: &str,
    template_name: &str,
) -> Result<(), String> {
    ensure_schema_structure_matches_template(&admin_pool, schema_name, template_name).await?;

    // Build TRUNCATE list from cached template table names.
    // Clones use CREATE TABLE LIKE, so test schema table names == template names.
    // Building in Rust avoids the slow `string_agg` query that scanned pg_tables
    // under heavy parallel catalog contention (1.6-2.1s per call).
    let template_table_names = get_template_table_names(database_url, template_name).await?;
    if template_table_names.is_empty() {
        return Err(format!("template {template_name} has no tables — cache may be stale"));
    }
    let trunc_list: String =
        template_table_names.iter().map(|name| format!("{schema_name}.{name}")).collect::<Vec<_>>().join(", ");
    let sql = format!("TRUNCATE TABLE {trunc_list} RESTART IDENTITY CASCADE");
    sqlx::raw_sql(safe(sql))
        .execute(&admin_pool)
        .await
        .map_err(|e| format!("TRUNCATE failed for {schema_name}: {e}"))?;

    // Re-seed reference/config tables from the template — the same set the clone
    // copies, taken from the shared constant so the two paths cannot drift.
    // These are small and fast to copy.
    // Use cached table names to check existence instead of per-table EXISTS queries.
    //
    // The names are copied out of the `&'static [&'static str]` before the loop:
    // iterating it directly leaves a `slice::Iter<'_, &str>` / `&&str` in the
    // generator's state across the awaits below, and rustc then fails to prove
    // this future `Send` ("not general enough"), which the janitor's blocking
    // bridge requires.
    let seed_tables: Vec<String> =
        synapse_common::test_isolation::SEED_REFERENCE_TABLES.iter().map(|table| (*table).to_string()).collect();
    for table in seed_tables {
        if !template_table_names.iter().any(|name| name == &table) {
            eprintln!("schema pool: {table} not found in template {template_name}, skipping reseed");
            continue;
        }

        let sql =
            format!("INSERT INTO {schema_name}.{table} SELECT * FROM {template_name}.{table} ON CONFLICT DO NOTHING");
        // Use raw_sql since table/schema names are validated identifiers
        if let Err(e) = sqlx::raw_sql(safe(sql)).execute(&admin_pool).await {
            // Seed copy failure IS fatal — tests that depend on config rows
            // (e.g. media upload needs server_media_quota id=1) will fail
            // silently if we pool a schema with missing seed data.
            return Err(format!(
                "seed copy for {table} failed in {schema_name}: {e} — schema will be dropped, not pooled"
            ));
        }
    }

    // `TRUNCATE ... RESTART IDENTITY` above put every sequence back at 1, and the
    // rows just copied back carry explicit ids starting at 1, so without this the
    // next default-id insert into a re-seeded table returns 1 and dies on a
    // duplicate key (measured: `server_media_quota_pkey`, `Key (id)=(1)`).
    synapse_common::test_isolation::advance_schema_sequences(&admin_pool, schema_name).await?;

    Ok(())
}

/// Compare a reusable schema's object inventory with the template's and fail on
/// any difference, so [`cleanup_schema`] DROPps it instead of parking it.
///
/// The inventory is the **name** set of tables, constraints and non-internal
/// triggers; definitions are skipped because the clone re-points every foreign
/// key at its own schema. Names still catch `ADD/DROP CONSTRAINT`, an extra
/// `CREATE TABLE` or a dropped trigger; phase 1d/1e restore the template's
/// index/constraint names, so a pristine clone compares equal. Foreign keys onto
/// a partitioned table carry a child clone per partition (`conparentid <> 0`);
/// the clone's partitions are plain tables and phase 2 replays parents only, so
/// those children are not expected. The child clones are excluded on **both**
/// sides: the template legitimately has them, and a schema built through a
/// migration replay (which keeps `events` partitioned) has them too, so
/// comparing them only ever produced spurious drift. Every non-child
/// table/constraint/trigger is still compared, so a test that leaves an extra
/// object behind is still reported (guarded by
/// `a_constraint_left_behind_by_a_test_is_reported_as_drift`). A failed
/// comparison fails closed (schema dropped), never open.
pub(crate) async fn ensure_schema_structure_matches_template(
    pool: &PgPool,
    schema_name: &str,
    template_name: &str,
) -> Result<(), String> {
    const DRIFT_SQL: &str = r#"
        WITH expected AS (
            SELECT 'table:' || tablename AS entry
              FROM pg_tables
             WHERE schemaname = $1 AND tablename <> $3
            UNION ALL
            SELECT 'constraint:' || c.conname AS entry
              FROM pg_constraint c
              JOIN pg_namespace n ON n.oid = c.connamespace
             WHERE n.nspname = $1 AND NOT (c.contype = 'f' AND c.conparentid <> 0)
            UNION ALL
            SELECT 'trigger:' || t.tgname AS entry
              FROM pg_trigger t
              JOIN pg_class c ON c.oid = t.tgrelid
              JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = $1 AND NOT t.tgisinternal
        ), actual AS (
            SELECT 'table:' || tablename AS entry
              FROM pg_tables
             WHERE schemaname = $2
            UNION ALL
            SELECT 'constraint:' || c.conname AS entry
              FROM pg_constraint c
              JOIN pg_namespace n ON n.oid = c.connamespace
             WHERE n.nspname = $2 AND NOT (c.contype = 'f' AND c.conparentid <> 0)
            UNION ALL
            SELECT 'trigger:' || t.tgname AS entry
              FROM pg_trigger t
              JOIN pg_class c ON c.oid = t.tgrelid
              JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = $2 AND NOT t.tgisinternal
        )
        SELECT entry
          FROM ((SELECT entry FROM expected EXCEPT SELECT entry FROM actual)
                UNION ALL
                (SELECT entry FROM actual EXCEPT SELECT entry FROM expected)) AS drift
         ORDER BY entry
         LIMIT 5
        "#;

    let drift: Vec<String> = sqlx::query_scalar(DRIFT_SQL)
        .bind(template_name)
        .bind(schema_name)
        .bind(synapse_common::test_isolation::TEMPLATE_READY_TABLE)
        .fetch_all(pool)
        .await
        .map_err(|error| format!("structure comparison of {schema_name} against {template_name} failed: {error}"))?;

    if drift.is_empty() {
        return Ok(());
    }
    Err(format!(
        "structure drift against template {template_name} ({}); schema will be dropped, not pooled",
        drift.join(", ")
    ))
}
