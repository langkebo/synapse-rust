use super::*;

/// Resolve the template schema name, creating it if necessary (one-time init).
/// Extracted from prepare_shared_test_pool for reuse by acquire_pooled_schema.
pub(crate) async fn get_template_schema_name(database_url: &str) -> Result<String, String> {
    if let Some(schema_name) = configured_test_db_template_schema() {
        ensure_template_schema_exists(database_url, &schema_name).await?;
        Ok(schema_name)
    } else {
        Ok(TEMPLATE_SCHEMA_NAME
            .get_or_try_init(|| async { get_or_create_default_template_schema(database_url).await })
            .await?
            .clone())
    }
}

/// Lazily populate and return the cached template table names.
/// Used to build TRUNCATE lists without re-querying pg_tables (the string_agg
/// query was a slow-statement hotspot under parallel test load).
pub(crate) async fn get_template_table_names(
    database_url: &str,
    template_name: &str,
) -> Result<&'static Vec<String>, String> {
    TEMPLATE_TABLE_NAMES
        .get_or_try_init(|| async {
            let admin_pool = tokio::time::timeout(
                configured_test_pool_connect_timeout(),
                synapse_common::test_isolation::connect_pool_with_handshake_retry(
                    database_url,
                    1,
                    Duration::from_secs(5),
                ),
            )
            .await
            .map_err(|_| "timed out connecting to read template table names".to_string())?
            .map_err(|e| format!("failed to connect for template table names: {e}"))?;

            let names: Vec<String> = sqlx::query_scalar!(
                "SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND c.relkind = 'r' ORDER BY c.relname",
                template_name
            )
            .fetch_all(&admin_pool)
            .await
            .map_err(|e| format!("failed to list template table names: {e}"))?;
            admin_pool.close().await;
            Ok(names)
        })
        .await
}

pub(crate) async fn get_or_create_default_template_schema(database_url: &str) -> Result<String, String> {
    let template_name = default_template_schema_name();
    if template_schema_is_ready(database_url, &template_name).await? {
        tracing::debug!("Reusing existing test template schema: {}", template_name);
        return Ok(template_name);
    }

    tracing::debug!("Creating new test template schema: {}", template_name);
    init_template_schema(database_url, &template_name).await?;
    Ok(template_name)
}

pub(crate) async fn init_template_schema(database_url: &str, template_name: &str) -> Result<(), String> {
    let connect_timeout = configured_test_pool_connect_timeout();
    let admin_pool = connect_admin_pool(database_url, connect_timeout).await?;

    // Cross-process advisory lock: prevents concurrent init_template_schema
    // calls from racing when nextest uses process-per-test. The lock key is
    // a fixed hash of "synapse_test_template_init" — same across processes.
    // Without this, two processes can simultaneously DROP/CREATE the template
    // and public schemas, causing "duplicate key value violates unique
    // constraint pg_namespace_nspname_index" errors.
    let template_lock_key: i64 = 8723419; // fixed key for template init
    let lock_start = std::time::Instant::now();
    loop {
        let locked: bool = sqlx::query_scalar!(r#"SELECT pg_try_advisory_lock($1) AS "locked!""#, template_lock_key)
            .fetch_one(&admin_pool)
            .await
            .map_err(|e| format!("failed to acquire template init advisory lock: {e}"))?;
        if locked {
            break;
        }
        if lock_start.elapsed() > std::time::Duration::from_secs(120) {
            return Err("timed out waiting for template init advisory lock (another process may be stuck)".to_string());
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }

    // Drop if leftover from a previous crash
    drop(sqlx::query(safe(format!("DROP SCHEMA IF EXISTS {template_name} CASCADE"))).execute(&admin_pool).await);

    // Clean up leftover tables in `public` schema from historical test runs.
    // If public.{table} exists, migration's `CREATE TABLE IF NOT EXISTS {table}`
    // would skip creating it in the template schema — causing missing-table
    // errors in cloned schemas. We use DROP SCHEMA CASCADE (single operation)
    // instead of per-table DROP to avoid "out of shared memory" when hundreds of
    // leftover tables exist.
    //
    // ⚠️ THIS IS DESTRUCTIVE AND IT HAS ALREADY DESTROYED A REAL DATABASE.
    //
    // On 2026-09-12 this line emptied the *deployed* `synapse` database three
    // times (253 tables -> 3, `schema_migrations` 37 -> 0) because the suite was
    // pointed at the app's own database via `TEST_DATABASE_URL`. The template is
    // rebuilt whenever `template_schema_fingerprint()` changes (any migration
    // edit), so simply *running tests* was enough to wipe production data. It
    // also explains the "mysterious" 904-failure baselines: a vanished baseline
    // makes every DB-backed test fail with `relation ... does not exist`.
    //
    // "Safe in test envs" was an assumption, not a check. Make it a check:
    // refusing to proceed is always better than silently emptying a database
    // that might be someone's deployment.
    //
    // NB: 数据库名判据——名字含 `test`（如 CI 里统一使用的 `synapse_test`）
    // 的库视为测试库，本就应当被 DROP 重建，无论它是否携带已应用的迁移。
    // 这一判据同时解决了 §3.2：旧判据只看 `public.schema_migrations` 是否存在，
    // 导致守卫连自己错误信息里建议的 `synapse_test` 也会拒绝（预迁移后该表存在）。
    let is_throwaway = std::env::var("SYNAPSE_TEST_ALLOW_PUBLIC_SCHEMA_WIPE").is_ok_and(|v| v == "1");
    let is_test_db = sqlx::query_scalar!(r#"SELECT current_database() AS "db!""#)
        .fetch_one(&admin_pool)
        .await
        .is_ok_and(|db| db.to_ascii_lowercase().contains("test"));
    if !is_throwaway && !is_test_db {
        // A database is treated as *not* throwaway if it carries applied
        // migrations but is not explicitly opted in and is not named like a
        // test database. That is exactly the shape of a deployed database, and
        // the shape of the one we destroyed.
        let applied: i64 = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!" FROM information_schema.tables WHERE table_schema = 'public' AND table_name = 'schema_migrations'"#,
        )
        .fetch_one(&admin_pool)
        .await
        .unwrap_or(0);
        if applied > 0 {
            return Err(String::from(
                "refusing to DROP SCHEMA public on a database that looks deployed (public.schema_migrations exists).\n                 This step is destructive and previously wiped a real deployment.\n                 Point the test suite at a throwaway database, e.g.\n                   TEST_DATABASE_URL=postgres://.../synapse_test cargo nt ...\n                 or set SYNAPSE_TEST_ALLOW_PUBLIC_SCHEMA_WIPE=1 if this database really is disposable."
            ));
        }
    }
    drop(sqlx::query!("DROP SCHEMA IF EXISTS public CASCADE").execute(&admin_pool).await);
    drop(sqlx::query!("CREATE SCHEMA IF NOT EXISTS public").execute(&admin_pool).await);

    // Heal `public` against cross-schema foreign keys left behind by the
    // search_path-shadowing incident (2026-09-12).
    //
    // A migration that adds a constraint with unqualified
    // `ALTER TABLE t ADD CONSTRAINT ... REFERENCES p(x)` binds `t` and `p`
    // through `search_path`. When a leftover `public` copy of the table already
    // existed, `CREATE TABLE IF NOT EXISTS` in the baseline silently skipped
    // creating it in the target schema, and the constraint ended up attached to
    // `public.t` while pointing at a *transient test schema*. Every suite that
    // reaches the table through `public` then failed with SQLSTATE 23503 for a
    // row that demonstrably existed.
    //
    // Rebuilding the template from the now schema-pinned migrations fixes this
    // for fresh clones, but `public` is only cleaned above when the template is
    // rebuilt — so a database that already carries the corruption would stay
    // broken until its migration fingerprint changed. Re-point any such
    // constraint at the same-named table inside `public` so the repair is
    // idempotent and does not depend on a rebuild being triggered.
    if let Err(error) = heal_public_cross_schema_foreign_keys(&admin_pool).await {
        tracing::warn!("failed to heal public-schema shadowed foreign keys: {error}");
    }

    sqlx::query(safe(format!("CREATE SCHEMA IF NOT EXISTS {template_name}")))
        .execute(&admin_pool)
        .await
        .map_err(|error| format!("failed to create template schema {template_name}: {error}"))?;

    // Baseline extensions must live in `public` (NOT template_name) so their
    // functions (similarity(), %, digest(), crypt(), ...) are resolvable from
    // any clone via the standard search_path `test_XXX, public`; template_name
    // is NOT on a clone's search_path. See `synapse_common::test_extensions::PUBLIC_EXTENSIONS` for why the
    // extension cannot simply be cloned along with the template.
    synapse_common::test_extensions::pin_public_extensions(&admin_pool).await;

    let search_path_sql = format!("SET search_path TO {template_name}, public");
    let pool = tokio::time::timeout(
        connect_timeout,
        PgPoolOptions::new()
            .max_connections(configured_test_pool_max_connections())
            .min_connections(0)
            .acquire_timeout(Duration::from_secs(30))
            .idle_timeout(Some(Duration::from_secs(300)))
            .max_lifetime(Some(Duration::from_secs(600)))
            .after_connect(move |connection, _meta| {
                let search_path_sql = search_path_sql.clone();
                Box::pin(async move {
                    sqlx::query(safe(search_path_sql)).execute(connection).await?;
                    Ok(())
                })
            })
            .connect(database_url),
    )
    .await
    .map_err(|_| format!("failed to connect template pool: timed out after {connect_timeout:?}"))?
    .map_err(|error| format!("failed to connect template pool: {error}"))?;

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
    .map_err(|_| format!("template schema initialization timed out after {:?}", init_timeout))?
    .map_err(|error| format!("template schema initialization failed: {error}"))?;

    if !report.is_success {
        return Err(format!("template schema initialization errors: {}", report.errors.join(" | ")));
    }

    // Acquire write lock so no clone_schema_from_template can run concurrently.
    // The ALTER TABLEs below take AccessExclusiveLock on template tables; a
    // concurrent CREATE TABLE LIKE (AccessShareLock) would deadlock.
    {
        let _write_guard = TEMPLATE_RW_LOCK.write().await;
        ensure_test_schema_contract(&pool).await?;
    }
    mark_template_schema_ready(template_name)?;

    // Close the template pool — we only need it for initialization
    pool.close().await;

    // The freshly-built template is marked ready, so any template carrying an
    // older migration fingerprint can never be selected again. Drop them here
    // (rather than leaving them for a manual script) so a long-lived test
    // database cannot accumulate one 111-table schema per migration edit.
    if let Err(error) = prune_stale_template_schemas(&admin_pool, template_name).await {
        // Pruning is housekeeping: never fail template initialization over it.
        tracing::warn!(%error, "failed to prune superseded test template schemas");
    }

    // Release the cross-process advisory lock. On error paths, the lock is
    // released automatically when admin_pool (max_connections=1) is dropped
    // and its connection is closed.
    // `pg_advisory_unlock` 返回 bool：`query!` 对带返回列的语句产生 Map、没有 `.execute()`，
    // 所以这里用 `query_scalar!` 丢弃结果（与 `db_isolation.rs` 的同名调用一致）。
    drop(sqlx::query_scalar!("SELECT pg_advisory_unlock($1)", template_lock_key).fetch_optional(&admin_pool).await);

    Ok(())
}

/// Repair foreign keys in the `public` schema whose parent table lives in a
/// different schema — the signature of the 2026-09-12 search_path-shadowing
/// incident (see the call site in `init_template_schema`).
///
/// Each offending constraint is rebuilt as `public.<child> -> public.<parent>`,
/// where `<parent>` keeps the original parent *table name*. Constraints whose
/// parent table has no same-named counterpart in `public` are left alone and
/// reported, because silently dropping them would remove enforcement rather
/// than fix it.
///
/// Idempotent: after a successful pass there are no cross-schema FKs left in
/// `public`, so the scan matches nothing on the next call.
pub(crate) async fn heal_public_cross_schema_foreign_keys(admin_pool: &PgPool) -> Result<(), String> {
    heal_cross_schema_foreign_keys_in(admin_pool, "public").await
}

/// Implementation of [`heal_public_cross_schema_foreign_keys`], parameterised by
/// the schema to scan so it can be exercised against a throwaway schema in
/// tests without mutating the shared `public` schema.
///
/// Public so `tests/unit/` can build a corrupted schema, point this at it, and
/// assert the repair — the shared `public` schema must never be used as the test
/// fixture, because nextest runs tests in parallel processes against one
/// database.
pub async fn heal_cross_schema_foreign_keys_in(admin_pool: &PgPool, scan_schema: &str) -> Result<(), String> {
    #[derive(sqlx::FromRow)]
    struct ShadowedFk {
        conname: String,
        child: String,
        parent_name: String,
        parent_schema: String,
        delete_action: String,
        is_deferrable: bool,
        is_deferred: bool,
        columns: Vec<String>,
        parent_columns: Vec<String>,
    }

    let rows: Vec<ShadowedFk> = sqlx::query_as(
        r"
        SELECT
            c.conname,
            c.conrelid::regclass::text AS child,
            parent.relname AS parent_name,
            parent_ns.nspname AS parent_schema,
            c.confdeltype::text AS delete_action,
            c.condeferrable AS is_deferrable,
            c.condeferred AS is_deferred,
            ARRAY(
                SELECT a.attname FROM unnest(c.conkey) WITH ORDINALITY AS k(attnum, ord)
                JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum
                ORDER BY k.ord
            ) AS columns,
            ARRAY(
                SELECT a.attname FROM unnest(c.confkey) WITH ORDINALITY AS k(attnum, ord)
                JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.attnum
                ORDER BY k.ord
            ) AS parent_columns
        FROM pg_constraint c
        JOIN pg_class child_cls ON child_cls.oid = c.conrelid
        JOIN pg_namespace child_ns ON child_ns.oid = child_cls.relnamespace
        JOIN pg_class parent ON parent.oid = c.confrelid
        JOIN pg_namespace parent_ns ON parent_ns.oid = parent.relnamespace
        WHERE c.contype = 'f'
          AND child_ns.nspname = $1
          AND parent_ns.nspname <> $1
        ORDER BY c.conname
        ",
    )
    .bind(scan_schema)
    .fetch_all(admin_pool)
    .await
    .map_err(|error| format!("failed to query cross-schema foreign keys in {scan_schema}: {error}"))?;

    for row in rows {
        // Only tables that still exist inside the scan schema can be re-pointed;
        // the referenced parent must also exist there.
        let parent_exists: Option<String> =
            sqlx::query_scalar!("SELECT to_regclass($1)::text", format!("{scan_schema}.{}", row.parent_name))
                .fetch_one(admin_pool)
                .await
                .map_err(|e| format!("to_regclass failed: {e}"))?;
        if parent_exists.is_none() {
            tracing::warn!(
                constraint = %row.conname,
                child = %row.child,
                dangling_parent = format!("{}.{}", row.parent_schema, row.parent_name),
                "foreign key points at another schema and {scan_schema} has no same-named parent; leaving it for manual review"
            );
            continue;
        }

        let on_delete = match row.delete_action.as_str() {
            "c" => " ON DELETE CASCADE",
            "n" => " ON DELETE SET NULL",
            "d" => " ON DELETE SET DEFAULT",
            "r" => " ON DELETE RESTRICT",
            _ => "",
        };
        let deferrable = if row.is_deferrable {
            if row.is_deferred {
                " DEFERRABLE INITIALLY DEFERRED"
            } else {
                " DEFERRABLE INITIALLY IMMEDIATE"
            }
        } else {
            ""
        };

        let mut tx = admin_pool.begin().await.map_err(|error| format!("failed to open heal transaction: {error}"))?;
        sqlx::query(safe(format!("ALTER TABLE {} DROP CONSTRAINT {}", row.child, quote_ident(&row.conname))))
            .execute(&mut *tx)
            .await
            .map_err(|error| format!("failed to drop shadowed FK {}: {error}", row.conname))?;
        sqlx::query(safe(format!(
            "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({}){}{}",
            row.child,
            quote_ident(&row.conname),
            row.columns.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", "),
            quote_ident(scan_schema),
            quote_ident(&row.parent_name),
            row.parent_columns.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", "),
            on_delete,
            deferrable
        )))
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("failed to rebuild shadowed FK {}: {error}", row.conname))?;
        tx.commit().await.map_err(|error| format!("failed to commit heal of {}: {error}", row.conname))?;

        tracing::warn!(
            constraint = %row.conname,
            child = %row.child,
            was_parent = format!("{}.{}", row.parent_schema, row.parent_name),
            "repaired search_path-shadowed foreign key in {scan_schema} schema"
        );
    }

    Ok(())
}

/// Quote a SQL identifier for interpolation into DDL built with `format!`.
/// Mirrors what `format('%I')` does server-side.
pub(crate) fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}
