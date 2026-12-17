//! Shared test-isolation fixture: template schema + chunked clone.
//!
//! ## Why this module exists
//!
//! Two crates grew separate schema-per-test fixtures:
//!
//! * `synapse-storage::test_isolation` replayed the whole v11 baseline
//!   statement-by-statement **on every call** (measured: `baseline_replay`
//!   median 4.416s, 99% of fixture cost), then was changed to clone a template.
//! * `synapse-services::test_utils::prepare_isolated_test_pool` created an
//!   *empty* schema and let the runtime initializer (since deleted by ARC-04)
//!   fill it. That initializer did not create every baseline table (e.g. the
//!   retention tables), so queries silently fell back to the shared `public`
//!   schema via `search_path = <schema>, public` and tests leaked state into
//!   each other.
//!
//! One implementation, two callers. The baseline SQL is passed in by the caller
//! as a deliberate branch constraint: **`synapse-common` must not embed
//! migration files**. The `include_str!("../../migrations/…")` path is
//! mechanically available — this crate sits at the same directory depth as
//! `synapse-storage` and `synapse-services`, both of which use it — so the reason
//! is a design rule, not a path limitation. Keeping `migrations/` out of this
//! crate's build keeps the workspace-root SQL the single source of truth.

use crate::test_schema_guard::{register_schema_cleanup, schema_lease_key, SchemaCleanup};
use sqlx::postgres::{PgPool, PgPoolOptions};
use std::sync::Arc;
use std::time::Duration;

/// sqlx 0.9 要求动态 SQL 显式声明为可信；本模块里的 SQL 全由本地标识符拼装。
fn safe(sql: impl Into<String>) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(sql.into())
}

/// Advisory-lock key guarding shared template creation.
const TEMPLATE_ADVISORY_LOCK_KEY: i64 = 0x5359_4E41_5053_5445;

/// Upper bound on waiting for [`TEMPLATE_ADVISORY_LOCK_KEY`].
///
/// The build it guards is a one-time, seconds-long DDL replay. A holder that has
/// not released within this window is hung (killed mid-build, stuck statement,
/// leaked lock), and an unbounded wait would stall every later test process.
const TEMPLATE_LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(120);

/// Interval between `pg_try_advisory_lock` polls while waiting for the lock.
const TEMPLATE_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Marker table written into the template only after a complete build.
pub const TEMPLATE_READY_TABLE: &str = "_synapse_test_template_ready";

/// Prefix of the *file* marker name. Must stay in sync with
/// `scripts/cleanup_test_schemas.sh`, whose keep-reason #1 globs
/// `synapse_test_template_ready_*`.
pub const TEMPLATE_READY_MARKER_PREFIX: &str = "synapse_test_template_ready";

/// Directory holding the `synapse_test_template_ready_<schema>` files that record
/// which template schemas are live.
///
/// One definition, three consumers: this module (writes it for the isolation
/// template family), `synapse-test-utils` (writes it for the shared templates it
/// builds), and `scripts/cleanup_test_schemas.sh` (reads it to decide what to
/// keep). The path logic used to exist twice and the isolation family wrote **no**
/// file marker at all, so the cleanup script could not tell the current isolation
/// template from a superseded one and listed it as a deletion candidate
/// (follow-up doc §2.5).
///
/// `CARGO_TARGET_TMPDIR` is set by cargo for integration-test binaries; the
/// fallback is the workspace-root `target/tmp`, which is also the cleanup
/// script's default — so a locally-run script finds what a `--lib` test wrote.
pub fn template_marker_dir() -> std::path::PathBuf {
    let dir = std::env::var("CARGO_TARGET_TMPDIR")
        .ok()
        .map_or_else(
            || {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .join("target")
                    .join("tmp")
            },
            std::path::PathBuf::from,
        )
        .join("synapse_test_templates");
    drop(std::fs::create_dir_all(&dir));
    dir
}

/// Path of the ready-marker file that marks `schema_name` as a live template.
pub fn template_ready_marker_path(schema_name: &str) -> std::path::PathBuf {
    template_marker_dir().join(format!("{TEMPLATE_READY_MARKER_PREFIX}_{schema_name}"))
}

/// The template rows the **baseline migrations** seed, and therefore the only
/// tables [`SeedSource::Only`] ever has anything to copy for.
///
/// Measured against the inlined baseline file: `00000000_unified_schema_v12.sql`
/// seeds rows into exactly the tables listed below — five config/reference rows
/// plus the `m.tag` backfill (`room_account_data` is an `INSERT ... SELECT` over
/// `room_tags`, which is empty in a fresh database, so it contributes no rows).
/// (The former `00000001_extensions_v10.sql` no-op duplicate has been deleted.)
/// The template's other 250-odd tables
/// are empty, so this allowlist and [`SeedSource::Everything`] currently produce
/// row-identical clones.
///
/// That equality is not self-maintaining: it is pinned by
/// `the_seed_allowlist_matches_what_the_baseline_seeds`, which parses the inlined migrations
/// and goes red the moment a future migration seeds a fourth table. Without that
/// guard, a new seed would silently appear in `Everything` clones and silently
/// be missing from `Only` clones — a fork with no compiler or test signal.
///
/// Note the `users` table is deliberately absent, and the reason is no longer
/// "the `@admin:localhost` seed is skipped": that hardcoded `INSERT` was removed
/// from the v11 baseline (DB-04) and only an `UPDATE ... WHERE username = 'admin'`
/// over zero rows remains. A freshly migrated database has no users row.
pub const SEED_REFERENCE_TABLES: &[&str] = &[
    "event_search",
    "room_account_data",
    "room_summary_members",
    "server_media_quota",
    "server_retention_policy",
    "space_children",
    "space_hierarchy",
    "space_members",
    "sync_stream_id",
];

/// Which template rows a clone starts with.
///
/// Both variants read the same template schema; they differ only in which tables
/// phase 1b of [`clone_table_chunk_statement`] copies. They are deliberately distinct types
/// rather than a bare `&[&str]`: `Everything` copies whatever the template
/// happens to hold, while `Only` is a written-down contract that fails the clone
/// loudly if a named table has vanished from the template — a silently missing
/// config row surfaces much later as an unrelated test failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedSource<'a> {
    /// Phase 1b copies every baseline table. This is what every production call
    /// site uses, because none of them depends on a subset.
    Everything,
    /// Phase 1b copies only these tables. Any name absent from the template
    /// aborts the clone with `42P01` from the `INSERT` (fail loudly, never
    /// skip). An empty slice is legal and yields a structure-only clone.
    Only(&'a [&'a str]),
}

/// Build the phase 1b `WHERE` clause selecting which template tables phase 1b
/// copies the rows of.
///
/// Names are interpolated into a dollar-quoted `DO` block, so they are validated
/// as bare unquoted identifiers first. They all come from a `const &[&str]`, but
/// the check is what keeps a future caller from turning this into an injection
/// point. The readiness marker is always excluded: it exists only in the
/// template, so naming it would make the `INSERT` fail with `42P01`.
fn seed_where_clause(seeds: SeedSource<'_>) -> Result<String, String> {
    let tail = format!("tablename <> '{TEMPLATE_READY_TABLE}'");
    Ok(match seeds {
        SeedSource::Everything => tail,
        SeedSource::Only(names) => {
            for name in names {
                let ok =
                    !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
                if !ok {
                    return Err(format!("refusing to build a seed list from the non-identifier table name {name:?}"));
                }
            }
            if names.is_empty() {
                // A structure-only clone: no table matches, so phase 1b copies
                // nothing while phase 1 has already created every table.
                "1 = 0".to_string()
            } else {
                let list = names.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ");
                format!("tablename IN ({list}) AND {tail}")
            }
        }
    })
}

/// FNV-1a 64-bit fingerprint of the baseline SQL, as 16 hex chars.
pub fn baseline_fingerprint(baseline_sql: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in baseline_sql.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Name of the shared template schema for the given baseline content.
pub fn template_schema_name(baseline_sql: &str) -> String {
    format!("test_isolation_template_{}", baseline_fingerprint(baseline_sql))
}

/// First non-empty line of a statement, for error context.
pub fn first_line(s: &str) -> &str {
    s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
}

/// Removes `COPY ... FROM stdin;` ... `\.` blocks (seed data).
pub fn strip_copy_blocks(sql: &str) -> String {
    let mut out = String::new();
    let mut in_copy = false;
    for line in sql.split_inclusive('\n') {
        let t = line.trim_start();
        if !in_copy && t.starts_with("COPY") && t.contains("FROM stdin") {
            in_copy = true;
            continue;
        }
        if in_copy {
            if t.starts_with("\\.") {
                in_copy = false;
            }
            continue;
        }
        out.push_str(line);
    }
    out
}

/// Splits SQL text into individual statements, correctly handling:
/// - `--` line comments and `/* */` block comments (skipped, not emitted)
/// - `'...'` string literals (with `''` escapes)
/// - `"..."` quoted identifiers (with `""` escapes)
/// - `$$...$$` / `$tag$...$tag$` dollar-quoted bodies (functions, DO blocks)
/// - `;` statement terminators outside all of the above
///
/// Unlike a naive `split(';')`, a chunk that begins with a comment line is not
/// dropped together with the statements that follow it.
pub fn split_sql_statements(sql: &str) -> Vec<String> {
    let chars: Vec<char> = sql.chars().collect();
    let n = chars.len();
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut i = 0;

    while i < n {
        let c = chars[i];

        // `--` line comment: skip to end of line.
        if c == '-' && i + 1 < n && chars[i + 1] == '-' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        // `/* ... */` block comment.
        if c == '/' && i + 1 < n && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < n && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }

        // `'...'` string literal with `''` escapes.
        if c == '\'' {
            current.push(c);
            i += 1;
            while i < n {
                if chars[i] == '\'' {
                    if i + 1 < n && chars[i + 1] == '\'' {
                        current.push('\'');
                        current.push('\'');
                        i += 2;
                        continue;
                    }
                    current.push('\'');
                    i += 1;
                    break;
                }
                current.push(chars[i]);
                i += 1;
            }
            continue;
        }

        // `"..."` quoted identifier with `""` escapes.
        if c == '"' {
            current.push(c);
            i += 1;
            while i < n {
                if chars[i] == '"' {
                    if i + 1 < n && chars[i + 1] == '"' {
                        current.push('"');
                        current.push('"');
                        i += 2;
                        continue;
                    }
                    current.push('"');
                    i += 1;
                    break;
                }
                current.push(chars[i]);
                i += 1;
            }
            continue;
        }

        // `$tag$ ... $tag$` dollar-quoted body.
        if c == '$' {
            let mut j = i + 1;
            while j < n && chars[j] != '$' {
                j += 1;
            }
            if j < n {
                let tag: String = chars[i..=j].iter().collect();
                let tag_len = tag.len();
                current.push_str(&tag);
                let body_start = j + 1;
                i = body_start;
                let mut found = false;
                while i + tag_len <= n {
                    if chars[i..i + tag_len].iter().collect::<String>() == tag {
                        // Push the body AND the closing tag, not just the tag.
                        let seg: String = chars[body_start..i + tag_len].iter().collect();
                        current.push_str(&seg);
                        i += tag_len;
                        found = true;
                        break;
                    }
                    i += 1;
                }
                if !found {
                    let seg: String = chars[body_start..].iter().collect();
                    current.push_str(&seg);
                    i = n;
                }
                continue;
            }
            // Lone `$` — keep as ordinary character.
            current.push(c);
            i += 1;
            continue;
        }

        // Statement terminator outside strings/comments/dollar bodies.
        if c == ';' {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                statements.push(current);
            }
            current = String::new();
            i += 1;
            continue;
        }

        current.push(c);
        i += 1;
    }

    let trimmed = current.trim();
    if !trimmed.is_empty() {
        statements.push(current);
    }

    statements
}

/// Creates a pool connected to a fresh isolated schema per test.
///
/// The schema is cloned from the shared template that
/// [`ensure_template_schema`] builds from `baseline_sql`. Its lifetime is owned
/// by the shared janitor from construction onward, and the janitor drops it
/// only when no connection of the pool is still open (a connection-derived
/// lease, see `synapse_common::test_schema_guard`), so handing the pool to a
/// service that keeps an inner `PgPool` clone cannot drop the schema mid-test.
///
/// `baseline_sql` is the caller's copy of the workspace baseline: callers in
/// different crates must pass byte-identical strings so they all share one
/// template (the name is a content fingerprint). `tests/unit/test_isolation_unification_tests.rs`
/// pins each caller's input to the single v12 baseline.
pub struct IsolatedTestPool {
    pool: Arc<PgPool>,
    schema: String,
}

impl IsolatedTestPool {
    /// Create a new isolated test pool whose schema is a clone of the shared
    /// baseline template built from `baseline_sql`.
    pub async fn new(baseline_sql: &str) -> Result<Self, sqlx::Error> {
        let db_url = test_database_url();

        // Sweep before cloning: this path resolves its own URL and never passes
        // through `synapse-test-utils`, so the per-process sweep there does not
        // cover it. A process killed by a slow-timeout cannot drop its own
        // schema, and every later clone pays for the leftover in catalog reads.
        crate::test_schema_orphans::run_orphan_guard(&db_url).await.map_err(sqlx::Error::Protocol)?;

        let template = ensure_template_schema(&db_url, baseline_sql).await.map_err(sqlx::Error::Protocol)?;

        // Stamped name, not a uuid: the timestamp is the only creation record a
        // schema has, and the orphan sweep needs it to tell a live schema from
        // one whose process died (see `test_schema_orphans`).
        let schema = crate::test_schema_orphans::next_stamped_schema_name();

        // One round trip per baseline-table chunk, plus the unowned-sequence and
        // global phase-2 statements: every table, index, constraint, function,
        // view and trigger. The shared clone helper does not create the schema,
        // so the caller creates it and puts it first on the session `search_path`.
        let clone_pool = connect_pool_with_handshake_retry(&db_url, 1, Duration::from_secs(60))
            .await
            .map_err(sqlx::Error::Protocol)?;
        sqlx::query(safe(format!(r#"CREATE SCHEMA "{schema}""#))).execute(&clone_pool).await?;
        sqlx::query(safe(format!(r#"SET search_path TO "{schema}", public"#))).execute(&clone_pool).await?;
        clone_schema_from_template(&clone_pool, &schema, &template, SeedSource::Everything)
            .await
            .map_err(sqlx::Error::Protocol)?;
        drop(clone_pool);

        // Create test pool with isolated search_path.  Use `connect_lazy` so we
        // can also run a `SET search_path` on the first connection *before* any
        // other query.  `after_connect` only fires for connections acquired
        // from the pool after the initial `connect()` (which would otherwise
        // default to the `public` schema and leak data across parallel tests).
        //
        // Connection budget is deliberately minimal: db_tests issue queries
        // serially, so one connection suffices, and every pool holds its
        // connection open until the test ends.  With dozens of tests creating
        // isolated pools in parallel, an idle connection pool with a large
        // cap / no idle timeout can exceed the Postgres `max_connections`
        // limit (100) and make unrelated `test_pool()` connections fail.
        let pool_schema = schema.clone();
        let set_path_for_pool = format!(r#"SET search_path TO "{}", public"#, schema);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(30))
            .idle_timeout(Some(Duration::from_secs(60)))
            .after_connect(move |conn, _| {
                let schema = pool_schema.clone();
                Box::pin(async move {
                    sqlx::query(safe(format!(r#"SET search_path TO "{}", public"#, schema)))
                        .execute(&mut *conn)
                        .await?;
                    // Connection-derived lease: the janitor will not DROP this
                    // schema while any connection of this pool is open, so a
                    // service that keeps only an inner `PgPool` clone
                    // (`(**pool).clone()`) keeps the schema alive after this
                    // handle is dropped. PostgreSQL releases the lock when the
                    // connection closes.
                    //
                    // **Shared**, not exclusive: a pool may legitimately open
                    // several connections concurrently, and an exclusive lock
                    // here would make the second one block in `after_connect`
                    // until the first closed — i.e. silently pin the pool to one
                    // connection. The janitor takes the *exclusive* lock with
                    // `pg_try_advisory_lock`, which conflicts with every shared
                    // holder, so "exclusive acquired" still means "no connection
                    // is open".
                    sqlx::query("SELECT pg_advisory_lock_shared($1)")
                        .bind(schema_lease_key(&schema))
                        .execute(&mut *conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_lazy(&db_url)?;

        // Force a connection acquisition and immediately set the search_path.
        // This ensures even the very first connection (which bypasses
        // `after_connect`) lands in the correct schema.  Pre-warm the single
        // pooled connection so no later connection (created while the test is
        // running) can silently default to the `public` schema and leak data
        // across parallel tests.
        let mut conn = acquire_connection_with_handshake_retry(&pool).await?;
        sqlx::query(safe(set_path_for_pool)).execute(&mut *conn).await?;
        drop(conn);

        let pool = Arc::new(pool);
        // The schema's lifetime is owned by the shared janitor — the same
        // engine every other per-test schema uses — from construction onward.
        // The old bespoke `Drop` ran an unconditional `DROP SCHEMA`, which
        // raced services that held only an inner `PgPool` clone: it dropped the
        // schema out from under a live connection, and unqualified SQL then
        // resolved through `search_path` into the shared `public` schema. The
        // janitor's drop is lease-guarded instead, so it waits for the last
        // connection of the pool to close (see `synapse_common::test_schema_guard`).
        register_schema_cleanup(&pool, &schema, SchemaCleanup::drop_only(&db_url, &schema));

        Ok(Self { pool, schema })
    }

    /// Get the underlying pool.
    pub fn pool(&self) -> Arc<PgPool> {
        self.pool.clone()
    }

    /// Get the schema name for debugging.
    pub fn schema_name(&self) -> &str {
        &self.schema
    }
}

// NOTE on cleanup strategy (2026-09-11, revised 2026-09-19)
//
// `Drop::drop` is synchronous and cannot await, so an earlier version of this
// type delegated cleanup to a spawned thread that was joined before `drop`
// returned. That guaranteed the schema was gone before the process exited, but
// it decided "the test is done with the schema" from the *handle's* lifetime,
// which is not the same question: a service that stored an inner `PgPool` clone
// (`(**pool).clone()`) keeps querying the schema after the fixture's handle is
// dropped, and the unconditional `DROP SCHEMA` then sent its unqualified SQL to
// the shared `public` schema through `search_path` (the media flake, follow-up
// doc §1.9.1).
//
// Cleanup is now the shared janitor's job (registered in `new()`), and the
// janitor's drop is guarded by a **connection-derived lease**: every connection
// of this pool takes a session advisory lock in `after_connect`, and the DROP
// only runs once no connection holds it. That makes the release trigger the
// pool's connections, not this handle, and keeps process-exit reclamation
// deterministic through the janitor's `atexit` join.

mod clone_build;
/// The clone's phase 2: replays what `LIKE ... INCLUDING ALL` cannot copy.
#[cfg(any(test, feature = "test-utils"))]
mod clone_phase2;
mod clone_schema;
mod template_build;
mod test_db;

pub use clone_build::*;
pub use clone_schema::*;
pub use template_build::*;
pub use test_db::*;

#[cfg(test)]
mod tests;
