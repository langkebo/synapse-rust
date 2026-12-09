use super::*;

#[test]
fn fingerprint_is_stable_and_content_sensitive() {
    let a = baseline_fingerprint("CREATE TABLE users (id text);");
    let b = baseline_fingerprint("CREATE TABLE users (id text);");
    let c = baseline_fingerprint("CREATE TABLE users (id bigint);");
    assert_eq!(a, b, "same content must yield same fingerprint");
    assert_ne!(a, c, "changed content must yield a different fingerprint");
    assert_eq!(a.len(), 16, "fingerprint must be 16 hex chars");
    assert!(a.chars().all(|c| c.is_ascii_hexdigit()), "fingerprint must be hex, got {a}");
}

#[test]
fn template_name_embeds_the_fingerprint() {
    // Fixed expectation, deliberately NOT recomputed with `baseline_fingerprint`:
    // recomputing would make the assertion near-tautological (both sides would
    // go through the function under test) and would pin nothing about the
    // naming scheme. `56b2fd4971477b87` is the FNV-1a 64 of the SQL below.
    let sql = "CREATE TABLE users (id text);";
    let name = template_schema_name(sql);
    assert_eq!(name, "test_isolation_template_56b2fd4971477b87");
}

#[test]
fn split_handles_functions_do_blocks_and_comments() {
    let sql = r#"
-- leading comment before the users table
CREATE TABLE IF NOT EXISTS users (
    user_id TEXT NOT NULL,
    CONSTRAINT pk_users PRIMARY KEY (user_id)
);

CREATE OR REPLACE FUNCTION update_updated_ts_column()
RETURNS TRIGGER AS $$
BEGIN
    NEW.updated_ts = now();
    RETURN NEW; -- inner semicolon inside dollar body
END;
$$ LANGUAGE plpgsql;

DO $$
BEGIN
    INSERT INTO users (user_id) VALUES ('a;b'); -- semicolon inside a string
END $$;

/* block
   comment */
CREATE TABLE IF NOT EXISTS devices (
    id BIGSERIAL, -- trailing comment
    note TEXT DEFAULT 'it;s;fine'
);
"#;
    let stmts = split_sql_statements(sql);
    let heads: Vec<&str> = stmts.iter().map(|s| first_line(s)).collect();
    assert_eq!(
        heads,
        vec![
            "CREATE TABLE IF NOT EXISTS users (",
            "CREATE OR REPLACE FUNCTION update_updated_ts_column()",
            "DO $$",
            "CREATE TABLE IF NOT EXISTS devices ("
        ]
    );
    // The users CREATE TABLE must survive the preceding `--` comment chunk.
    assert!(stmts.iter().any(|s| s.trim_start().starts_with("CREATE TABLE IF NOT EXISTS users")));
    // Function body must stay in one piece (no cut at inner `;`, no truncation).
    assert!(stmts.iter().any(|s| s.contains("RETURN NEW") && s.contains("$$ LANGUAGE plpgsql")));
    // String containing semicolons must not split the DO block.
    assert!(stmts.iter().any(|s| s.contains("INSERT INTO users (user_id) VALUES ('a;b')")));
}

#[test]
fn split_handles_quoted_identifiers_and_escapes() {
    let sql = r#"
CREATE TABLE "my;table" (id TEXT);
INSERT INTO t VALUES ('it''s;here');
"#;
    let stmts = split_sql_statements(sql);
    assert_eq!(stmts.len(), 2);
    assert!(stmts[0].contains("\"my;table\""));
    assert!(stmts[1].contains("'it''s;here'"));
}

#[test]
fn strip_copy_blocks_removes_seed_data() {
    let sql = "CREATE TABLE t (id int);\nCOPY t (id) FROM stdin;\n1\n2\n\\.\nCREATE INDEX i ON t (id);\n";
    let out = strip_copy_blocks(sql);
    assert!(!out.contains("COPY"));
    assert!(!out.contains("FROM stdin"));
    assert!(!out.contains("\n1\n"));
    assert!(out.contains("CREATE INDEX i ON t (id);"));
}

/// Requires TEST_DATABASE_URL. Verifies the template carries the readiness
/// marker and the baseline probe table, and that a second
/// `ensure_template_schema` call is a genuine no-op: the schema's Postgres
/// `oid` (and obviously its name) are unchanged, so the template was reused
/// rather than dropped and rebuilt.
#[tokio::test]
async fn template_is_built_complete_and_reused() {
    require_db!(url);
    let baseline = "CREATE TABLE IF NOT EXISTS unify_probe (id bigint PRIMARY KEY);";
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("admin pool");
    let t1 = ensure_template_schema(&url, baseline).await.expect("first build");
    // `oid` is allocated per schema object and is not reused, so an unchanged
    // oid across the second call is what proves the `if ready { return Ok(()) }`
    // short-circuit was taken. Name equality alone would also hold for a
    // silent DROP + CREATE rebuild.
    let oid_after_first: i64 = sqlx::query_scalar("SELECT oid::bigint FROM pg_namespace WHERE nspname = $1")
        .bind(&t1)
        .fetch_one(&admin)
        .await
        .expect("read oid after first build");

    let t2 = ensure_template_schema(&url, baseline).await.expect("second call");
    assert_eq!(t1, t2, "same baseline content must reuse the same template");
    let oid_after_second: i64 = sqlx::query_scalar("SELECT oid::bigint FROM pg_namespace WHERE nspname = $1")
        .bind(&t1)
        .fetch_one(&admin)
        .await
        .expect("read oid after second call");
    assert_eq!(
        oid_after_first, oid_after_second,
        "template {t1} was dropped and recreated (oid {oid_after_first} -> {oid_after_second}); \
             the second call must reuse it instead of replaying the baseline"
    );

    let ready: bool = sqlx::query_scalar("SELECT to_regclass(format('%I.%I', $1, $2)) IS NOT NULL")
        .bind(&t1)
        .bind(TEMPLATE_READY_TABLE)
        .fetch_one(&admin)
        .await
        .expect("readiness query");
    assert!(ready, "template {t1} must carry the readiness marker");
    let has_table: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_tables WHERE schemaname = $1 AND tablename = 'unify_probe')",
    )
    .bind(&t1)
    .fetch_one(&admin)
    .await
    .expect("table query");
    assert!(has_table, "template must contain the baseline table");

    // Cleanup so repeated runs stay deterministic.
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{}" CASCADE"#, t1))).execute(&admin).await;
}

/// A schema that exists but has no readiness marker must be rebuilt, not
/// reused: cloning from an incomplete template silently falls back to
/// `public` through search_path.
#[tokio::test]
async fn incomplete_template_is_rebuilt() {
    require_db!(url);
    let baseline = "CREATE TABLE IF NOT EXISTS unify_probe2 (id bigint PRIMARY KEY);";
    let template = template_schema_name(baseline);
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("admin pool");
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#))).execute(&admin).await;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{template}""#))).execute(&admin).await.expect("create bare schema");

    let got = ensure_template_schema(&url, baseline).await.expect("rebuild");
    assert_eq!(got, template);
    let has_table: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_tables WHERE schemaname = $1 AND tablename = 'unify_probe2')",
    )
    .bind(&template)
    .fetch_one(&admin)
    .await
    .expect("table query");
    assert!(has_table, "bare schema must have been rebuilt with the baseline");

    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#))).execute(&admin).await;
}

/// `LIKE ... INCLUDING ALL` copies indexes but RENAMES them
/// (`idx_t_v_named` -> `t_v_idx`) and renames UNIQUE constraints
/// (`uq_c_pid_named` -> `c_pid_key`), while keeping PRIMARY KEY names.
/// Tests assert on those names (`has_index_named` has 24 call sites in
/// `tests/integration/schema_contract_p0_tests_migrated.rs`), and
/// `validate_clone` only compares counts, so a rename is invisible to it.
/// Phase 1d must restore the template's names exactly.
#[tokio::test]
async fn clone_preserves_index_and_unique_constraint_names() {
    require_db!(url);
    // D-80: the named-constraint shape is the one the real baseline uses
    // (`CONSTRAINT pk_x PRIMARY KEY`, `CONSTRAINT uq_x UNIQUE`), and it is the
    // one `LIKE ... INCLUDING ALL` renames. The earlier probe only used an
    // **unnamed** PK plus `CREATE UNIQUE INDEX`, both of which happened to
    // survive, so the rename went unnoticed.
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_named (id bigint, v text, w text,
    CONSTRAINT pk_unify_named PRIMARY KEY (id),
    CONSTRAINT uq_unify_named_v UNIQUE (v));
CREATE INDEX idx_unify_named_v ON unify_named (v);
CREATE UNIQUE INDEX uq_unify_named_w ON unify_named (w);
CREATE UNIQUE INDEX uq_unify_named_vw ON unify_named (v, w);
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    let schema = format!("unify_names_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{schema}""#))).execute(&pool).await.expect("create clone schema");
    sqlx::query(safe(format!(r#"SET search_path TO "{schema}", public"#))).execute(&pool).await.expect("set path");

    clone_schema_from_template(&pool, &schema, &template, SeedSource::Everything).await.expect("clone");

    // Every index NAME in the template for this table must exist verbatim
    // in the clone.
    let template_names: Vec<String> = sqlx::query_scalar(
        r#"
            SELECT ci.relname
            FROM pg_index i
            JOIN pg_class ci ON ci.oid = i.indexrelid
            JOIN pg_class t ON t.oid = i.indrelid
            JOIN pg_namespace n ON n.oid = t.relnamespace
            WHERE n.nspname = $1 AND t.relname = 'unify_named'
            ORDER BY ci.relname
            "#,
    )
    .bind(&template)
    .fetch_all(&pool)
    .await
    .expect("template index names");
    let clone_names: Vec<String> = sqlx::query_scalar(
        r#"
            SELECT ci.relname
            FROM pg_index i
            JOIN pg_class ci ON ci.oid = i.indexrelid
            JOIN pg_class t ON t.oid = i.indrelid
            JOIN pg_namespace n ON n.oid = t.relnamespace
            WHERE n.nspname = $1 AND t.relname = 'unify_named'
            ORDER BY ci.relname
            "#,
    )
    .bind(&schema)
    .fetch_all(&pool)
    .await
    .expect("clone index names");

    assert_eq!(
        clone_names, template_names,
        "clone index names must match the template exactly; \
             `LIKE ... INCLUDING ALL` renames them (idx_x -> x_idx) and phase 1d must undo that"
    );
    assert!(
        template_names.iter().any(|n| n == "idx_unify_named_v"),
        "sanity: the template must actually carry the named index"
    );
    for expected in ["pk_unify_named", "uq_unify_named_v"] {
        assert!(
            template_names.iter().any(|n| n == expected),
            "sanity: the template must carry the named constraint's index {expected}; \
                 without it this probe cannot catch the D-80 rename"
        );
    }

    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
}
