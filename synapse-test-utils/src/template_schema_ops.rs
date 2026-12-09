use super::*;

pub(crate) async fn ensure_template_schema_exists(database_url: &str, schema_name: &str) -> Result<(), String> {
    let admin_pool = connect_admin_pool(database_url, configured_test_pool_connect_timeout()).await?;

    let exists = sqlx::query_scalar!(
        r#"
        SELECT EXISTS (
            SELECT 1
            FROM information_schema.schemata
            WHERE schema_name = $1
        ) AS "exists!"
        "#,
        schema_name
    )
    .fetch_one(&admin_pool)
    .await
    .map_err(|error| format!("failed to verify template schema {schema_name}: {error}"))?;

    if !exists {
        return Err(format!("configured template schema does not exist: {schema_name}"));
    }

    Ok(())
}

// The ready-marker directory/file helpers now live in
// `synapse_common::test_isolation` — one definition shared with the isolation
// template family (which previously wrote no file marker at all, so
// `cleanup_test_schemas.sh` treated the current isolation template as a deletion
// candidate; follow-up doc §2.5). Re-exported under the old names so this module's
// call sites and the marker reader keep a single path convention.
use synapse_common::test_isolation::template_ready_marker_path;

/// Drop template schemas superseded by `keep`.
///
/// `default_template_schema_name()` embeds a fingerprint of every migration file
/// (name + size + mtime), so **every migration edit mints a new template name**.
/// Nothing used to delete the previous one, so a long-lived test database
/// accumulated one full 111-table schema per migration change (40 were present
/// on 2026-09-12). They are pure waste: `template_schema_is_ready` only ever
/// consults the current fingerprint, so an old template can never be selected
/// again.
///
/// Safety rules, in order:
/// 1. `keep` is never a candidate.
/// 2. Only names matching `test_template_v<rev>_<16 hex>` are candidates — a
///    configured `TEST_DB_TEMPLATE_SCHEMA` (arbitrary user name, possibly a
///    production database's `public`) can therefore never match.
/// 3. A candidate is dropped only if `keep` actually exists, so a failed build
///    can never leave the database with no template at all.
///
/// Returns the names dropped. Idempotent.
///
/// Public so `tests/unit/` can exercise the drop/preserve decision against
/// throwaway schemas instead of the real template set — through
/// [`prune_stale_template_schemas_in`] inside a rolled-back transaction, because
/// the sweep cannot tell a throwaway `keep` from the real one and would
/// otherwise delete the template a concurrent test is cloning from.
pub async fn prune_stale_template_schemas(admin_pool: &PgPool, keep: &str) -> Result<Vec<String>, String> {
    let mut conn = admin_pool
        .acquire()
        .await
        .map_err(|error| format!("failed to acquire a connection to prune templates: {error}"))?;
    let dropped = prune_stale_template_schemas_in(&mut conn, keep).await?;

    // Marker files are outside the database, so they are removed only after the
    // DROPs above have run on the connection (each one autocommits). Callers that
    // drive the sweep inside a transaction they intend to roll back must use
    // [`prune_stale_template_schemas_in`] directly, or a surviving template would
    // lose its run-speed marker.
    for schema in &dropped {
        drop(std::fs::remove_file(template_ready_marker_path(schema)));
    }

    Ok(dropped)
}

/// The sweep behind [`prune_stale_template_schemas`], over a borrowable
/// connection, so a caller can run it inside a transaction it rolls back.
///
/// Only the tests need that: the sweep drops **every** member of
/// `test_template_v<rev>_<hex>` except `keep`, so exercising it against the live
/// database with a synthetic `keep` deletes the template a concurrent test may be
/// cloning from. Measured on a full gate: the template vanished between
/// `acquire_pooled_schema`'s readiness check and its clone, and
/// `pooled_schema_reseed_tests::pooled_schema_can_insert_into_a_reseeded_table`
/// failed with `schema "test_template_v2_…" does not exist`. PostgreSQL DDL is
/// transactional, so a test that runs this inside a rolled-back transaction
/// observes the same drop/preserve decisions without touching the real set.
pub async fn prune_stale_template_schemas_in(conn: &mut sqlx::PgConnection, keep: &str) -> Result<Vec<String>, String> {
    let keep_exists: bool =
        sqlx::query_scalar!(r#"SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1) AS "exists!""#, keep)
            .fetch_one(&mut *conn)
            .await
            .map_err(|error| format!("failed to check template {keep}: {error}"))?;
    if !keep_exists {
        return Err(format!("refusing to prune templates: replacement template {keep} does not exist"));
    }

    // `test_template_v2_<16 hex chars>` — anchored, so no other family matches.
    let stale: Vec<String> = sqlx::query_scalar!(
        "SELECT nspname FROM pg_namespace
         WHERE nspname ~ '^test_template_v[0-9]+_[0-9a-f]{16}$'
           AND nspname <> $1
         ORDER BY nspname",
        keep
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|error| format!("failed to list stale templates: {error}"))?;

    let mut dropped = Vec::new();
    for schema in stale {
        match sqlx::query(safe(format!("DROP SCHEMA IF EXISTS {} CASCADE", quote_ident(&schema))))
            .execute(&mut *conn)
            .await
        {
            Ok(_) => dropped.push(schema),
            Err(error) => {
                tracing::warn!(schema = %schema, %error, "failed to drop stale test template schema");
            }
        }
    }

    if !dropped.is_empty() {
        tracing::info!(count = dropped.len(), keep = %keep, "pruned superseded test template schemas");
    }
    Ok(dropped)
}

pub(crate) async fn template_schema_is_ready(database_url: &str, schema_name: &str) -> Result<bool, String> {
    let marker_path = template_ready_marker_path(schema_name);
    if !marker_path.exists() {
        return Ok(false);
    }

    // Also verify the schema still exists (in case someone dropped it manually)
    let admin_pool = connect_admin_pool(database_url, configured_test_pool_connect_timeout()).await?;

    let exists = sqlx::query_scalar!(
        r#"
        SELECT EXISTS (
            SELECT 1
            FROM information_schema.schemata
            WHERE schema_name = $1
        ) AS "exists!"
        "#,
        schema_name
    )
    .fetch_one(&admin_pool)
    .await
    .map_err(|error| format!("failed to verify template schema existence for {schema_name}: {error}"))?;

    if !exists {
        // Schema disappeared, remove stale marker
        drop(std::fs::remove_file(marker_path));
        return Ok(false);
    }

    Ok(true)
}

pub(crate) fn default_template_schema_name() -> String {
    format!("test_template_v{}_{}", TEST_TEMPLATE_SCHEMA_REVISION, template_schema_fingerprint())
}

/// Locate the workspace `migrations/` directory.
///
/// It cannot be derived from this crate's own layout: `CARGO_MANIFEST_DIR` is
/// `synapse-test-utils/`, which has no `migrations/`. The previous
/// `join("migrations")` therefore always missed, `read_dir` failed, and the
/// fingerprint below silently degraded to the constant `migrations-dir-missing` —
/// so **editing the baseline never rebuilt the template** and the whole integration
/// suite kept exercising a stale schema (observed 2026-09-18: making
/// `e2ee_audit_log.device_id` nullable had no effect until the template was dropped
/// by hand). `migrations/README.md` claims the opposite ("内容指纹随之变化，会铸造一次
/// 新模板"), which is only true once this resolves correctly.
// reason: 测试基建：找不到 `migrations/` 说明工作区布局被破坏；静默降级会让整条集成链跑陈旧 schema（见上方注释）
#[allow(clippy::expect_used)]
pub(crate) fn workspace_migrations_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .map(|ancestor| ancestor.join("migrations"))
        .find(|candidate| {
            candidate.is_dir()
                && fs::read_dir(candidate).is_ok_and(|mut entries| {
                    entries
                        .any(|entry| entry.is_ok_and(|entry| entry.path().extension().is_some_and(|ext| ext == "sql")))
                })
        })
        .expect(
            "no workspace `migrations/` directory containing .sql files was found at or above \
             CARGO_MANIFEST_DIR; test templates cannot be fingerprinted against the schema",
        )
}

pub(crate) fn template_schema_fingerprint() -> String {
    // Hashing ~250KB of SQL on every acquire would be pure waste; the answer cannot
    // change within a process.
    static FINGERPRINT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FINGERPRINT.get_or_init(compute_template_schema_fingerprint).clone()
}

/// Whether a regular file in `migrations/` is an input to the template schema.
///
/// Only `*.sql` is. The directory also holds documentation (`README.md`,
/// `INDEXES.md`) which is legitimately edited; the fingerprint has to answer
/// "is this schema still the one the migrations describe?", and a `.md` file
/// never creates a table. Including documentation meant a pure doc edit renamed
/// the template (`4dbe2a3f35bb97eb` → `854961cd2ea546e5`, observed 2026-09-18)
/// and triggered a needless full rebuild (~35–60s), while making "editing
/// `migrations/` re-mints the template" a noisy signal.
pub fn is_schema_input(file_name: &str) -> bool {
    std::path::Path::new(file_name).extension().is_some_and(|extension| extension == "sql")
}

/// Build the manifest whose FNV-1a hash is the template fingerprint.
///
/// Split out of [`compute_template_schema_fingerprint`] so that "which files
/// count as schema input" is directly testable against a scratch directory,
/// without the workspace ``migrations/`` path or `tempfile`.
// reason: 指纹构建器读取迁移目录/文件失败时直接 panic —— 静默跳过会让指纹不再描述 schema，
// 导致继续复用旧模板（sweep D1）；该函数仅用于测试基础设施，失败即夹具环境损坏。
#[allow(clippy::panic)]
pub fn template_schema_manifest(migrations_dir: &std::path::Path) -> String {
    let mut manifest =
        format!("schema-rev:{TEST_TEMPLATE_SCHEMA_REVISION};contract-sql:{};", ensure_test_schema_contract_sql());

    // Hash the file **contents**, not (length, mtime): a `git checkout`/`git stash`
    // rewrites mtimes without changing content (needless rebuild) while a same-length
    // edit can keep both (stale template served for a changed schema). Content is the
    // only signal that matches the question being asked — "is this schema still the
    // one the migrations describe?".
    let mut migration_entries: Vec<(String, String)> = fs::read_dir(migrations_dir)
        .unwrap_or_else(|error| panic!("cannot read migrations directory {}: {error}", migrations_dir.display()))
        .filter_map(|entry| {
            // Every failure in this loop changes the fingerprint, so none of them
            // may be skipped. The old shape used `.filter_map(Result::ok)` for the
            // directory entries and `fs::read(..).ok()?` for the contents: a file
            // that could not be stat'ed or read silently dropped out of the
            // manifest, the fingerprint stopped describing the schema, and the
            // stale template kept being served (sweep D1 — note the line above
            // already used `panic!`, so only these two were swallowing).
            let entry =
                entry.unwrap_or_else(|error| panic!("cannot read an entry of {}: {error}", migrations_dir.display()));
            let file_type =
                entry.file_type().unwrap_or_else(|error| panic!("cannot stat {}: {error}", entry.path().display()));
            if !file_type.is_file() {
                return None;
            }
            let file_name = entry.file_name().to_str().map_or_else(
                || panic!("migrations entry is not valid UTF-8: {}", entry.path().display()),
                str::to_string,
            );
            if !is_schema_input(&file_name) {
                return None;
            }
            let contents = fs::read(entry.path())
                .unwrap_or_else(|error| panic!("cannot read schema input {}: {error}", entry.path().display()));
            Some((file_name, format!("{:016x}", fnv1a64(&contents))))
        })
        .collect();
    migration_entries.sort();
    for (file_name, content_hash) in migration_entries {
        manifest.push_str(&format!("{file_name}:{content_hash};"));
    }

    manifest
}

pub(crate) fn compute_template_schema_fingerprint() -> String {
    let manifest = template_schema_manifest(&workspace_migrations_dir());
    format!("{:016x}", fnv1a64(manifest.as_bytes()))
}

pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub(crate) fn mark_template_schema_ready(schema_name: &str) -> Result<(), String> {
    let marker_path = template_ready_marker_path(schema_name);
    let timestamp = current_timestamp_millis().to_string();
    std::fs::write(&marker_path, timestamp)
        .map_err(|error| format!("failed to write template ready marker to {:?}: {error}", marker_path))?;

    Ok(())
}
