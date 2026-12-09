use super::*;

// ============================================================================
// Shared baseline template
// ============================================================================
//
// Before: `IsolatedTestPool::new()` split and executed the v11 baseline (253
// CREATE TABLE + 373 CREATE INDEX + 45 ALTER TABLE + functions/views/triggers)
// as one round trip *per statement* on every call. Measured on the instrumented
// build (`[ISO_TIMING]`, 89-case cohort): `baseline_replay` median 4.416s, 99%
// of fixture setup; under `--test-threads 8` this DDL storm contends and the
// tail crosses the 30s acquire window, surfacing as `Operation timed out`.
//
// After: the baseline is applied exactly once per database into a *template*
// schema, and each test clones it with a bounded number of `DO $$` round trips
// (see `clone_statements`), one per chunk of baseline tables, so no single
// transaction holds the whole baseline's lock set.
//
// Serialization: nextest runs one process per test, so a process-local
// `OnceLock` cannot stop concurrent processes from racing to `CREATE SCHEMA`.
// A session-level advisory lock serializes the build across processes. It must
// outlive individual statements, so it is session-scoped (`pg_advisory_lock`)
// rather than transaction-scoped.

/// Ensure the shared template schema exists and is complete for `baseline_sql`.
///
/// Returns the template schema name (`template_schema_name(baseline_sql)`).
/// Safe to call concurrently from many processes: the build runs under a
/// session-scoped `pg_advisory_lock`, which is always released — including on
/// failure — because a leaked advisory lock deadlocks every later process.
///
/// The baseline SQL is passed in by the caller as a deliberate branch
/// constraint: `synapse-common` must not embed migration files, even though
/// `include_str!("../../migrations/…")` is mechanically available from this
/// crate's directory depth (see the module docs).
pub async fn ensure_template_schema(db_url: &str, baseline_sql: &str) -> Result<String, String> {
    ensure_template_schema_with_lock_timeout(db_url, baseline_sql, TEMPLATE_LOCK_WAIT_TIMEOUT).await
}

/// [`ensure_template_schema`], with the advisory-lock wait bound injected.
///
/// The timeout is a parameter (rather than an environment read) so the
/// timeout path is unit-testable without holding the shared lock for the full
/// 120s default. Every production caller uses [`ensure_template_schema`].
pub(crate) async fn ensure_template_schema_with_lock_timeout(
    db_url: &str,
    baseline_sql: &str,
    lock_wait: Duration,
) -> Result<String, String> {
    let template = template_schema_name(baseline_sql);
    let admin_pool = connect_admin_pool(db_url, &template).await?;

    // The advisory lock is session-scoped, so it must be taken and released on
    // the same connection that performs the build.
    let mut conn = admin_pool
        .acquire()
        .await
        .map_err(|e| format!("failed to acquire admin connection for template {template}: {e}"))?;

    acquire_template_lock(&mut conn, lock_wait).await?;

    let result = build_template(&mut conn, &template, baseline_sql).await;

    // Housekeeping (§15.2): drop superseded `test_isolation_template_*`
    // fingerprints while still holding the advisory lock, and only after the
    // current template is verified present (the audit's "confirm the
    // replacement exists before deleting" safety order). Best-effort: a
    // working template must never fail because cleanup stumbled.
    if result.is_ok() {
        match prune_isolation_templates(&mut conn, &template).await {
            Ok(dropped) if !dropped.is_empty() => {
                tracing::info!(count = dropped.len(), keep = %template, "pruned superseded test isolation template schemas");
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "failed to prune superseded test isolation template schemas");
            }
        }
    }

    // Always release, even on failure: a leaked advisory lock deadlocks every
    // later process.
    if let Err(error) =
        sqlx::query("SELECT pg_advisory_unlock($1)").bind(TEMPLATE_ADVISORY_LOCK_KEY).execute(&mut *conn).await
    {
        tracing::error!("failed to release the template advisory lock: {error}");
    }

    result?;
    Ok(template)
}

/// Connect the template admin pool, retrying a transient handshake failure.
///
/// Under `cargo nextest` every test case is its own process, so a full run
/// opens thousands of short-lived admin pools in parallel. A very small number
/// of those connections die while the wire protocol is still decoding the
/// startup exchange (`unknown message type: '\0'` — a garbled/closed socket, not
/// a rejected login). The next attempt opens a fresh TCP connection, so a
/// bounded retry removes that noise without hiding a persistent failure: after
/// the third attempt the error is still returned.
pub(crate) async fn connect_admin_pool(db_url: &str, template: &str) -> Result<PgPool, String> {
    const ADMIN_POOL_CONNECT_ATTEMPTS: u32 = 3;
    let mut last_error = String::new();
    for attempt in 1..=ADMIN_POOL_CONNECT_ATTEMPTS {
        let connected =
            PgPoolOptions::new().max_connections(2).acquire_timeout(Duration::from_secs(60)).connect(db_url).await;
        match connected {
            Ok(pool) => return Ok(pool),
            Err(error) => {
                last_error = error.to_string();
                if attempt < ADMIN_POOL_CONNECT_ATTEMPTS {
                    tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
                }
            }
        }
    }
    Err(format!(
        "failed to connect admin pool for template {template} after {ADMIN_POOL_CONNECT_ATTEMPTS} attempts: {last_error}"
    ))
}

/// Is this failure a transport-level handshake flake worth one more fresh
/// connection?
///
/// A full gate runs ~10k short-lived test processes, each opening its own admin
/// pool. Under that churn sqlx occasionally reads a NUL byte while decoding the
/// server's startup exchange (`unknown message type: '\0'`) or sees the socket
/// closed mid-handshake. The connection never completed, so the next attempt
/// opens a genuinely new TCP connection; retrying says nothing about the
/// database being reachable, and a persistent failure still surfaces after the
/// last attempt.
pub fn is_transient_handshake_error(message: &str) -> bool {
    message.contains("unknown message type") || message.contains("connection closed")
}

/// Open an admin pool, retrying only [`is_transient_handshake_error`] faults.
///
/// Every fixture that opens a fresh admin pool used to call
/// `PgPoolOptions::connect` once, so one garbled handshake failed a whole test
/// process before any test body ran (measured on `/tmp/full_gate6.log`:
/// `api_federation_tests::test_federation_public_rooms_post_filter_room_types_selects_normal_and_space_rooms`
/// and `synapse-storage push::db_tests::test_get_pushers_with_none_device_id`).
/// The retry is bounded (3 attempts, 200ms×attempt backoff) and transient-only,
/// so a wrong URL / rejected login still fails immediately with its own message.
///
/// The error is the underlying sqlx message; callers prepend their own context
/// (`failed to connect admin pool: …`, `failed to connect for template table
/// names: …`) exactly as they did around a bare `connect`.
pub async fn connect_pool_with_handshake_retry(
    database_url: &str,
    max_connections: u32,
    acquire_timeout: Duration,
) -> Result<PgPool, String> {
    const HANDSHAKE_ATTEMPTS: u32 = 3;
    let mut last_error = String::new();
    for attempt in 1..=HANDSHAKE_ATTEMPTS {
        let connected = PgPoolOptions::new()
            .max_connections(max_connections)
            .acquire_timeout(acquire_timeout)
            .connect(database_url)
            .await;
        match connected {
            Ok(pool) => return Ok(pool),
            Err(error) => {
                last_error = error.to_string();
                if attempt == HANDSHAKE_ATTEMPTS || !is_transient_handshake_error(&last_error) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
            }
        }
    }
    Err(last_error)
}

/// Acquire one connection from a pool, retrying transient handshake faults.
///
/// `connect_lazy` defers the first TCP connection to the initial `acquire()`,
/// so the same garbled-handshake flake can hit there rather than in
/// [`connect_pool_with_handshake_retry`].
pub async fn acquire_connection_with_handshake_retry(
    pool: &PgPool,
) -> Result<sqlx::pool::PoolConnection<sqlx::Postgres>, sqlx::Error> {
    const ACQUIRE_ATTEMPTS: u32 = 3;
    let mut last_error: Option<sqlx::Error> = None;
    for attempt in 1..=ACQUIRE_ATTEMPTS {
        match pool.acquire().await {
            Ok(conn) => return Ok(conn),
            Err(error) => {
                let message = error.to_string();
                let transient = is_transient_handshake_error(&message);
                last_error = Some(error);
                if attempt == ACQUIRE_ATTEMPTS || !transient {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
            }
        }
    }
    // 循环至少跑一轮（`ACQUIRE_ATTEMPTS >= 1`），所以 `last_error` 必为 `Some`。
    // 这里**不写 `unreachable!()`**：本模块在**非 test 构建**里也会编译
    // （`synapse-common/src/lib.rs:112`：`pub mod test_isolation`，不挂 cfg），
    // 而生产代码不允许 panic 宏（门禁 `-D clippy::unreachable`）。
    if let Some(error) = last_error {
        return Err(error);
    }
    Err(sqlx::Error::Configuration("ACQUIRE_ATTEMPTS must be >= 1".into()))
}

/// Take the session-scoped template advisory lock, bounded by `lock_wait`.
///
/// `pg_advisory_lock` blocks forever. A holder that never releases — a process
/// killed mid-build, a stuck statement, a leaked lock — therefore stalls every
/// later test process, and the pool's `acquire_timeout` does not cover a lock
/// wait inside an already-acquired connection. Polling `pg_try_advisory_lock`
/// against a deadline bounds the wait and surfaces a descriptive error naming
/// the key and the elapsed wait. It also leaves the connection's own settings
/// untouched, unlike `SET lock_timeout`/`statement_timeout`, which would leak
/// into the baseline DDL executed after the lock is taken.
pub(crate) async fn acquire_template_lock(conn: &mut sqlx::PgConnection, lock_wait: Duration) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + lock_wait;
    loop {
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(TEMPLATE_ADVISORY_LOCK_KEY)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| format!("failed to try the template advisory lock: {e}"))?;
        if acquired {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "timed out after {lock_wait:?} waiting for the template advisory lock \
                 (key {:#x}); another test process is building the shared template and has not \
                 released it. Waiting forever would block every later process, so the wait is \
                 bounded and reported instead.",
                TEMPLATE_ADVISORY_LOCK_KEY
            ));
        }
        tokio::time::sleep(TEMPLATE_LOCK_POLL_INTERVAL).await;
    }
}

/// Grace window protecting a template that other in-flight test processes may
/// still be cloning from. A candidate is dropped only when its readiness
/// marker is older than this window (see [`prune_isolation_templates`]).
pub(crate) const TEMPLATE_PRUNE_GRACE: Duration = Duration::from_secs(6 * 60 * 60);

/// Drop superseded `test_isolation_template_<fingerprint>` schemas.
///
/// ## Why this exists (§15.2)
///
/// [`template_schema_name`] is an FNV-1a hash of the baseline SQL, so **every
/// baseline edit mints a new template and orphans the old one** — and the
/// shared module's own lib tests mint a fresh fingerprint per distinct
/// `let baseline = ...` string (13 of them). Before this function nothing ever
/// deleted those orphans: on a long-lived dev database each full template is
/// 254 tables / ~1,197 objects, and the audit measured 2,457 leaked objects
/// across 7 templates. The root fixture has always pruned its own
/// `test_template_v<rev>_<hex>` family (`src/test_utils.rs::prune_stale_template_schemas`);
/// this closes the same gap for the shared module's family.
///
/// ## Why it is not a plain "delete everything except keep"
///
/// The root function can prune every non-`keep` match because the root
/// template name is derived from a single migration fingerprint shared by one
/// crate. This family is **cross-crate and test-local**: `synapse-storage` and
/// `synapse-services` share the real baseline fingerprint, while lib tests mint
/// their own. Two nextest processes running concurrently legitimately use
/// different fingerprints — `DROP ... CASCADE` on a template another session
/// is mid-`clone_schema_from_template` from would fail that unrelated test.
///
/// So the rule is age-based rather than "!= keep": drop a candidate only once
/// its readiness marker has gone stale beyond [`TEMPLATE_PRUNE_GRACE`].
/// [`build_template`] refreshes that marker on every path — including the
/// already-ready fast path — so "recently used" is measured by *last use*, not
/// build time, and an actively-cloned template keeps itself alive. A template
/// left incomplete by a crashed build has no marker at all and is dropped
/// immediately: holding the advisory lock means no other builder is mid-build,
/// and a clone against an incomplete template is already unusable. A marker
/// table with zero rows (a template built before the marker-row change) is
/// spared too — it is treated as legacy-and-possibly-in-use until its next
/// `ensure_template_schema` backfills a row.
///
/// The anchor `^test_isolation_template_[0-9a-f]{16}$` cannot match the
/// root crate's `test_template_v<rev>_<hex>`, the services'
/// `test_template_<pid>`, per-test clones (`test_<uuid>`,
/// `tstest_*`), or the `test_*` residue from §9.
///
/// [`keep`] is verified present before anything is dropped, so a failure in
/// the current build can never leave the database template-less. Returns the
/// names dropped.
/// The template advisory lock is **not optional** here.
///
/// [`prune_isolation_templates`] classifies a template with no readiness-marker
/// table as an interrupted build and drops it. That classification is only
/// sound while no builder can sit between `CREATE SCHEMA` and `CREATE TABLE
/// <marker>` — the window every builder covers by holding
/// [`TEMPLATE_ADVISORY_LOCK_KEY`] for the whole build. This wrapper used to run
/// unlocked, so a concurrent prune dropped templates **mid-build**; measured
/// 2026-09-19 with a hammer probe, 30 of 30 concurrent builds died with
/// `relation "…_synapse_test_template_ready" does not exist`, which is how an
/// unrelated test (`validate_clone_rejects_an_incomplete_clone`) came to fail
/// at random in full-suite runs. The documented precondition is now enforced
/// instead of merely documented.
pub async fn prune_stale_isolation_templates(admin_pool: &PgPool, keep: &str) -> Result<Vec<String>, String> {
    let mut conn = admin_pool
        .acquire()
        .await
        .map_err(|error| format!("failed to acquire connection to prune isolation templates: {error}"))?;

    acquire_template_lock(&mut conn, TEMPLATE_LOCK_WAIT_TIMEOUT).await?;
    let result = prune_isolation_templates(&mut conn, keep).await;
    if let Err(error) =
        sqlx::query("SELECT pg_advisory_unlock($1)").bind(TEMPLATE_ADVISORY_LOCK_KEY).execute(&mut *conn).await
    {
        tracing::error!("failed to release the template advisory lock after pruning: {error}");
    }

    result
}

/// [`prune_stale_isolation_templates`] over a borrowable connection, so the
/// caller can run it while still holding the advisory lock.
pub(crate) async fn prune_isolation_templates(
    conn: &mut sqlx::PgConnection,
    keep: &str,
) -> Result<Vec<String>, String> {
    // Safety order (same as the root fixture): never prune before the
    // replacement template is confirmed present.
    let keep_exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)")
        .bind(keep)
        .fetch_one(&mut *conn)
        .await
        .map_err(|error| format!("failed to check template {keep}: {error}"))?;
    if !keep_exists {
        return Err(format!("refusing to prune isolation templates: current template {keep} does not exist"));
    }

    // List all `test_isolation_template_<16hex>` candidates except `keep`.
    let candidates: Vec<String> = sqlx::query_scalar(
        "SELECT nspname FROM pg_namespace
         WHERE nspname ~ '^test_isolation_template_[0-9a-f]{16}$'
           AND nspname <> $1
         ORDER BY nspname",
    )
    .bind(keep)
    .fetch_all(&mut *conn)
    .await
    .map_err(|error| format!("failed to list stale isolation templates: {error}"))?;

    let mut dropped = Vec::new();
    for schema in candidates {
        // Query the marker's max built_at for this schema.
        let full_table = format!("{schema}.{TEMPLATE_READY_TABLE}");
        let table_exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(&full_table)
            .fetch_one(&mut *conn)
            .await
            .map_err(|error| format!("failed to check readiness marker for {schema}: {error}"))?;

        let eligible_to_drop = if !table_exists {
            // No marker = incomplete build, safe to drop while holding the lock
            true
        } else {
            // Query the marker's row count and age. A legacy template (created
            // before this code) has an empty marker table; treat it as "used"
            // until it gets backfilled by the next build (which does DELETE+INSERT).
            let row_count: i64 = match sqlx::query_scalar(safe(format!("SELECT count(*) FROM {full_table}")))
                .fetch_one(&mut *conn)
                .await
            {
                Ok(count) => count,
                // The candidate was dropped between `to_regclass` and here: it is
                // already gone, so there is nothing left to prune.
                Err(error) if is_vanished_candidate(&error) => continue,
                Err(error) => return Err(format!("failed to count marker rows for {schema}: {error}")),
            };

            if row_count == 0 {
                // Legacy template: marker table exists but has no rows, so its
                // age is unknowable — and it may be mid-clone by a pre-upgrade
                // process. Backfill a fresh timestamp (starting its age clock)
                // and spare it this pass; if it is a dead orphan it ages out
                // after the grace window, and if it is in use it keeps getting
                // refreshed by its own ensure calls.
                if let Err(error) =
                    sqlx::query(safe(format!("INSERT INTO {full_table} DEFAULT VALUES"))).execute(&mut *conn).await
                {
                    tracing::warn!(schema = %schema, %error, "failed to backfill a legacy template readiness marker");
                }
                false
            } else {
                // Fresh marker with at least one row — check age
                let stale_secs: Option<i64> = match sqlx::query_scalar(safe(format!(
                    "SELECT EXTRACT(EPOCH FROM age(now(), max(built_at)))::BIGINT FROM {full_table}"
                )))
                .fetch_one(&mut *conn)
                .await
                {
                    Ok(secs) => secs,
                    // Same race, one statement later: `count(*)` succeeded, then
                    // a concurrent cleanup dropped the candidate.
                    Err(error) if is_vanished_candidate(&error) => continue,
                    Err(error) => return Err(format!("failed to read marker age for {schema}: {error}")),
                };

                stale_secs.is_some_and(|secs| secs > TEMPLATE_PRUNE_GRACE.as_secs() as i64)
            }
        };

        if !eligible_to_drop {
            continue;
        }

        match sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&mut *conn).await {
            Ok(_) => {
                // Drop the file marker too: a marker for a schema that no longer
                // exists would keep `cleanup_test_schemas.sh` from ever reporting
                // the name as stale (same bookkeeping `synapse-test-utils` does
                // when it prunes its own family).
                let marker_path = template_ready_marker_path(&schema);
                if marker_path.exists() {
                    if let Err(error) = std::fs::remove_file(&marker_path) {
                        tracing::warn!(path = %marker_path.display(), %error, "failed to remove the pruned template's ready marker");
                    }
                }
                dropped.push(schema);
            }
            Err(error) => {
                tracing::warn!(schema = %schema, %error, "failed to drop stale test isolation template schema");
            }
        }
    }
    Ok(dropped)
}

/// True when `error` is PostgreSQL's `undefined_table` (SQLSTATE 42P01).
///
/// [`prune_isolation_templates`] probes a candidate with three *separate*
/// statements (`to_regclass` → `count(*)` → `max(built_at)`), each its own
/// implicit transaction. Tests clean up their own baseline templates with a
/// plain `DROP SCHEMA ... CASCADE` and do not hold
/// [`TEMPLATE_ADVISORY_LOCK_KEY`], so a candidate can disappear between any two
/// probes. 42P01 in that window means "the candidate is already gone", not
/// "prune is broken" — callers must skip it instead of surfacing an error.
pub(crate) fn is_vanished_candidate(error: &sqlx::Error) -> bool {
    matches!(error.as_database_error().and_then(|db| db.code()), Some(code) if code == "42P01")
}

/// Build (or reuse) the template schema on an already-locked connection.
///
/// A template carrying the readiness marker is complete and returned as-is.
/// Anything else — absent, or a previous build interrupted by timeout / SIGKILL
/// / panic — is dropped and rebuilt from scratch. Cloning from an incomplete
/// template would silently fall back to the shared `public` schema through
/// `search_path`.
/// 原子刷新模板的就绪标记行：要么"恰好一行且 `built_at = now()`"，要么保持原样。
///
/// 存在的理由见 [`build_template`] ready 分支的注释：分两条语句写会留下零行中间态，
/// 而零行在 prune 语义里等于"遗留模板"。
pub(crate) async fn refresh_template_marker_row(
    conn: &mut sqlx::PgConnection,
    marker: &str,
) -> Result<(), sqlx::Error> {
    let mut tx = sqlx::Connection::begin(conn).await?;
    sqlx::query(safe(format!("DELETE FROM {marker}"))).execute(&mut *tx).await?;
    sqlx::query(safe(format!("INSERT INTO {marker} DEFAULT VALUES"))).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn build_template(
    conn: &mut sqlx::PgConnection,
    template: &str,
    baseline_sql: &str,
) -> Result<(), String> {
    let ready: bool = sqlx::query_scalar("SELECT to_regclass(format('%I.%I', $1, $2)) IS NOT NULL")
        .bind(template)
        .bind(TEMPLATE_READY_TABLE)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| format!("failed to read the readiness marker of template {template}: {e}"))?;
    if ready {
        // Refresh the marker so an actively-used template stays inside the
        // prune age gate — `built_at` means "last time this fingerprint was
        // requested", not original build time (§15.2). DELETE + INSERT keeps
        // exactly one row at now() and also **backfills** a legacy template
        // whose marker table predates the row-seed change (it has a table but
        // zero rows, so `max(built_at)` would otherwise read NULL). Best-effort:
        // a failed refresh only matters once the multi-hour grace window has
        // passed, and must never fail an otherwise healthy template.
        let marker = format!("\"{template}\".\"{TEMPLATE_READY_TABLE}\"");
        // 两步必须在**同一个事务**里：分开写各自 best-effort，一旦 INSERT 失败，
        // DELETE 已经提交 ⇒ 标记表被留在**零行**状态。而零行是有语义的 ——
        // `prune_isolation_templates` 把零行当"遗留模板、可能正在被克隆"予以豁免，
        // `prune_backfills_legacy_zero_row_marker_and_spares_it` 又断言"新建的模板至少一行"，
        // 两条语义在零行这一点上正好冲突（2026-10-26：`--workspace --lib --all-features`
        // 下见过该断言失败，单跑与单 crate 全量均通过）。
        // 事务化后语义变成"要么恰好一行且是 now()，要么保持原样"，零行不可达。
        match refresh_template_marker_row(conn, &marker).await {
            Ok(()) => {}
            Err(error) => tracing::warn!(
                %error,
                template = %template,
                "failed to refresh the template readiness marker; previous rows are preserved"
            ),
        }
        return Ok(());
    }

    // Either absent, or a previous build was interrupted (timeout / SIGKILL /
    // panic) and left a table-less schema. Cloning from an incomplete template
    // would silently fall back to `public` via search_path, so rebuild.
    sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{}" CASCADE"#, template)))
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("failed to drop the incomplete template schema {template}: {e}"))?;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{}""#, template)))
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("failed to create the template schema {template}: {e}"))?;
    sqlx::query(safe(format!(r#"SET search_path TO "{}", public"#, template)))
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("failed to set search_path to the template schema {template}: {e}"))?;

    // Fail loudly: a partially applied baseline leaves the template incomplete,
    // and every clone would then silently read/write the shared `public` schema.
    let baseline_sql = strip_copy_blocks(baseline_sql);
    for stmt in split_sql_statements(&baseline_sql) {
        let trimmed = stmt.trim();
        if trimmed.is_empty() {
            continue;
        }
        sqlx::query(safe(trimmed)).execute(&mut *conn).await.map_err(|error| {
            format!("template baseline statement failed: {error} | stmt head: {}", first_line(trimmed))
        })?;
    }

    // Readiness marker: written only after every statement succeeded, so its
    // presence is a truthful statement about completeness.
    sqlx::query(safe(format!(
        r#"CREATE TABLE "{}"."{TEMPLATE_READY_TABLE}" (built_at timestamptz NOT NULL DEFAULT now())"#,
        template
    )))
    .execute(&mut *conn)
    .await
    .map_err(|e| format!("failed to write the readiness marker of template {template}: {e}"))?;

    // Seed the marker with a row so `max(built_at)` is non-NULL.  Without this
    // row the readiness table is empty, `max` is NULL, and the age-based
    // prune would treat the fresh template as stale and immediately drop it.
    sqlx::query(safe(format!(r#"INSERT INTO "{}"."{TEMPLATE_READY_TABLE}" DEFAULT VALUES"#, template)))
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("failed to seed the readiness marker of template {template}: {e}"))?;

    // Publish the same conclusion as a *file*, because
    // `scripts/cleanup_test_schemas.sh` cannot see the in-schema marker table: its
    // keep list is built from `synapse_test_template_ready_*` files. Best-effort —
    // an unwritable target directory must not fail template construction (the
    // template itself is complete and usable; only the cleanup hint is missing).
    let marker_path = template_ready_marker_path(template);
    if let Err(error) = std::fs::write(&marker_path, b"") {
        tracing::warn!(
            path = %marker_path.display(),
            %error,
            "could not write the template ready marker file; cleanup_test_schemas.sh will not \
             recognise this template without --keep-template"
        );
    }

    Ok(())
}
