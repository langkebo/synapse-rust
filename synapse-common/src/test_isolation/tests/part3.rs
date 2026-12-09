use super::*;

/// A replayed trigger must reference the clone's function, not the
/// template's.
///
/// Re-pointing only the `ON` clause left `EXECUTE FUNCTION {template}.f()`
/// in place, so every clone held a dependency on the template schema;
/// `ensure_template_schema` drops an incomplete template with `CASCADE`,
/// which would then cascade into every clone's triggers. Runtime routing
/// happened to keep working because the PL/pgSQL body resolves unqualified
/// names via the session `search_path` — the dependency was real regardless.
#[tokio::test]
async fn clone_retargets_trigger_functions_to_the_clone() {
    require_db!(url);
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_trg_tbl (id bigint PRIMARY KEY, n int);
CREATE FUNCTION unify_trg_fn() RETURNS trigger AS $$
BEGIN
    NEW.n := NEW.n + 1;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER unify_trg AFTER INSERT ON unify_trg_tbl FOR EACH ROW EXECUTE FUNCTION unify_trg_fn();
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    let clone = format!("unify_trg_clone_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("admin pool");
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(&admin).await;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{clone}""#))).execute(&admin).await.expect("create clone schema");
    sqlx::query(safe(format!(r#"SET search_path TO "{clone}", public"#))).execute(&pool).await.expect("set path");

    clone_schema_from_template(&pool, &clone, &template, SeedSource::Everything).await.expect("clone");

    // A fresh connection keeps the clone schema off `search_path`, so
    // `pg_get_triggerdef` renders the function schema-qualified.
    let def: String = sqlx::query_scalar(
        r#"
            SELECT pg_get_triggerdef(t.oid)
            FROM pg_trigger t
            JOIN pg_class c ON c.oid = t.tgrelid
            JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = $1 AND c.relname = 'unify_trg_tbl' AND NOT t.tgisinternal
            "#,
    )
    .bind(&clone)
    .fetch_one(&admin)
    .await
    .expect("trigger definition");
    assert!(
        def.contains(&format!("EXECUTE FUNCTION {clone}.")),
        "trigger must execute the clone's function, got: {def}"
    );
    assert!(!def.contains(&template), "trigger must not reference the template schema, got: {def}");

    let foreign_deps: i64 = sqlx::query_scalar(
        r#"
            SELECT count(*)
            FROM pg_depend d
            JOIN pg_trigger t ON t.oid = d.objid
            JOIN pg_class c ON c.oid = t.tgrelid
            JOIN pg_namespace n ON n.oid = c.relnamespace
            JOIN pg_proc p ON p.oid = d.refobjid
            JOIN pg_namespace pn ON pn.oid = p.pronamespace
            WHERE d.classid = 'pg_trigger'::regclass AND n.nspname = $1 AND pn.nspname <> $1
            "#,
    )
    .bind(&clone)
    .fetch_one(&admin)
    .await
    .expect("trigger dependency count");
    assert_eq!(foreign_deps, 0, "clone triggers must not depend on another schema's functions");

    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(&admin).await;
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#))).execute(&admin).await;
}

/// The clone must not clobber the caller's remaining `search_path`
/// entries.
///
/// The documented precondition only guarantees the path *begins* with the
/// clone schema, so a hard-coded `<clone>, public` tail silently drops
/// e.g. an `extensions` entry for the rest of the session.
#[tokio::test]
async fn clone_preserves_the_caller_search_path_tail() {
    require_db!(url);
    let baseline = "CREATE TABLE IF NOT EXISTS unify_path_tbl (id bigint PRIMARY KEY);";
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    let clone = format!("unify_path_clone_{}", uuid::Uuid::new_v4().as_simple());
    let extra = format!("unify_path_extra_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("admin pool");
    for schema in [&clone, &extra] {
        let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&admin).await;
        sqlx::query(safe(format!(r#"CREATE SCHEMA "{schema}""#))).execute(&admin).await.expect("create schema");
    }
    sqlx::query(safe(format!(r#"SET search_path TO "{clone}", "{extra}", public"#)))
        .execute(&pool)
        .await
        .expect("set path");

    clone_schema_from_template(&pool, &clone, &template, SeedSource::Everything).await.expect("clone");

    let effective: String = sqlx::query_scalar("SHOW search_path").fetch_one(&pool).await.expect("show path");
    assert!(effective.contains(&extra), "the caller's `{extra}` entry was dropped: {effective}");
    let clone_pos = effective.find(&clone).expect("clone must stay on the path");
    let extra_pos = effective.find(&extra).expect("extra must stay on the path");
    assert!(clone_pos < extra_pos, "the clone must remain first on the path: {effective}");

    for schema in [&clone, &extra] {
        let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&admin).await;
    }
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#))).execute(&admin).await;
}

/// The clone must carry the template's **rows**, not only its structure.
///
/// `CREATE TABLE ... (LIKE ... INCLUDING ALL)` copies structure only, so
/// every clone silently lost the singleton rows the v11 baseline seeds
/// (`sync_stream_id`, `server_retention_policy`, `server_media_quota`),
/// while the previous statement-by-statement fixture had them. The
/// materialized view is asserted too because it is populated at creation
/// time: creating it over an empty table and filling the base table
/// afterwards would leave it permanently stale at 0 rows.
#[tokio::test]
async fn clone_copies_seeded_rows() {
    require_db!(url);
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_seeded (id bigint PRIMARY KEY, note text NOT NULL);
INSERT INTO unify_seeded (id, note) VALUES (1, 'seeded'), (2, 'also-seeded') ON CONFLICT DO NOTHING;
CREATE MATERIALIZED VIEW unify_seeded_mv AS SELECT id FROM unify_seeded;
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");

    // The template itself must carry the seed rows; otherwise the clone
    // assertion below would be comparing against a bad fixture.
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("admin pool");
    let template_rows: i64 = sqlx::query_scalar(safe(format!(r#"SELECT count(*) FROM "{template}".unify_seeded"#)))
        .fetch_one(&admin)
        .await
        .expect("template row count");
    assert_eq!(template_rows, 2, "the template must hold the baseline's seeded rows");

    let clone = format!("unify_seed_clone_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(&admin).await;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{clone}""#))).execute(&pool).await.expect("create clone schema");
    sqlx::query(safe(format!(r#"SET search_path TO "{clone}", public"#))).execute(&pool).await.expect("set path");

    clone_schema_from_template(&pool, &clone, &template, SeedSource::Everything).await.expect("clone");

    // Content, not just cardinality: an off-by-one positional copy could
    // still produce two rows with the wrong values.
    let rows: Vec<(i64, String)> =
        sqlx::query_as(safe(format!(r#"SELECT id, note FROM "{clone}".unify_seeded ORDER BY id"#)))
            .fetch_all(&pool)
            .await
            .expect("clone rows");
    assert_eq!(
        rows,
        vec![(1, "seeded".to_string()), (2, "also-seeded".to_string())],
        "the clone must carry the template's seeded row data, not just its structure"
    );

    let matview_rows: i64 = sqlx::query_scalar(safe(format!(r#"SELECT count(*) FROM "{clone}".unify_seeded_mv"#)))
        .fetch_one(&pool)
        .await
        .expect("matview row count");
    assert_eq!(matview_rows, 2, "a matview populated at clone time must see the copied rows");

    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(&admin).await;
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#))).execute(&admin).await;
}

/// A clone must own its own sequences instead of drawing ids from the
/// template's.
///
/// `CREATE TABLE ... (LIKE ... INCLUDING ALL)` copies a `BIGSERIAL` column's
/// DEFAULT *expression* — `nextval('<template>.<seq>'::regclass)` — and
/// creates no sequence in the clone. Measured on the real template: a clone
/// of `server_retention_policy` owned **0** sequences and its `id` default
/// still named
/// `test_isolation_template_bec240fb79ed438b.server_retention_policy_id_seq`.
/// The baseline seeds that row with an explicit `id = 1`, so the template
/// sequence can sit at its start (`last_value = 1, is_called = false`) and an
/// `INSERT` that omits `id` fails with `duplicate key value violates unique
/// constraint`. The pre-unification fixture gave every schema fresh
/// sequences, so this was an isolation regression.
#[tokio::test]
async fn clone_owns_its_sequences_and_can_insert_without_id() {
    require_db!(url);
    // The explicit-id seed is load-bearing: it leaves the template's
    // sequence uncalled at its start value, which is exactly what makes a
    // template-backed clone collide.
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_seq_tbl (id BIGSERIAL PRIMARY KEY, note text NOT NULL);
INSERT INTO unify_seq_tbl (id, note) VALUES (1, 'seed') ON CONFLICT DO NOTHING;
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    let clone = format!("unify_seq_clone_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("admin pool");
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(&admin).await;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{clone}""#))).execute(&pool).await.expect("create clone schema");
    sqlx::query(safe(format!(r#"SET search_path TO "{clone}", public"#))).execute(&pool).await.expect("set path");

    clone_schema_from_template(&pool, &clone, &template, SeedSource::Everything).await.expect("clone");

    // 1. The clone owns a sequence. Before the phase-1c fix this was 0 and
    //    the clone borrowed the template's.
    let clone_seqs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relkind = 'S'",
    )
    .bind(&clone)
    .fetch_one(&admin)
    .await
    .expect("clone sequence count");
    assert_eq!(clone_seqs, 1, "the clone must own its own sequence, not borrow the template's");

    // 2. The column default names the CLONE's sequence.
    let default_expr: String = sqlx::query_scalar(
        "SELECT pg_get_expr(ad.adbin, ad.adrelid) \
             FROM pg_attrdef ad \
             JOIN pg_class c ON c.oid = ad.adrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_attribute a ON a.attrelid = ad.adrelid AND a.attnum = ad.adnum \
             WHERE n.nspname = $1 AND c.relname = 'unify_seq_tbl' AND a.attname = 'id'",
    )
    .bind(&clone)
    .fetch_one(&admin)
    .await
    .expect("clone default expression");
    assert!(
        default_expr.contains(&clone),
        "the clone's id default must name the clone's sequence, got: {default_expr}"
    );
    assert!(
        !default_expr.contains(&template),
        "the clone's id default must not name the template's sequence, got: {default_expr}"
    );

    // 3. The copied row is present and the clone sequence has advanced past
    //    it: an insert that omits `id` succeeds with the next id. This is the
    //    exact statement that failed with a duplicate-key error before the
    //    fix.
    let (id, note): (i64, String) = sqlx::query_as(safe(format!(
        r#"INSERT INTO "{clone}".unify_seq_tbl (note) VALUES ('after') RETURNING id, note"#
    )))
    .fetch_one(&pool)
    .await
    .expect("a default-id insert must not collide with the copied row");
    assert_eq!((id, note.as_str()), (2, "after"), "the clone sequence must continue past the copied row");

    // 4. The template is untouched: it still owns exactly its own sequence
    //    and still holds only the seed row.
    let template_seqs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = $1 AND c.relkind = 'S'",
    )
    .bind(&template)
    .fetch_one(&admin)
    .await
    .expect("template sequence count");
    assert_eq!(template_seqs, 1, "the template must keep exactly its own sequence");
    let template_rows: i64 = sqlx::query_scalar(safe(format!(r#"SELECT count(*) FROM "{template}".unify_seq_tbl"#)))
        .fetch_one(&admin)
        .await
        .expect("template row count");
    assert_eq!(template_rows, 1, "the clone's insert must not have landed in the template");

    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(&admin).await;
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#))).execute(&admin).await;
}
