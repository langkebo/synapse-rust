use super::*;

/// The clone must reproduce the template's inventory exactly. A shortfall
/// is what makes queries fall back to `public`.
/// The `WHERE` clause phase 1b is built with, and the validation that keeps
/// a table name from escaping its string literal.
#[test]
fn seed_where_clause_selects_the_requested_tables() {
    let all = seed_where_clause(SeedSource::Everything).expect("everything");
    assert_eq!(all, format!("tablename <> '{TEMPLATE_READY_TABLE}'"));
    assert!(!all.contains("IN ("), "the default must not restrict the copied set");

    let some = seed_where_clause(SeedSource::Only(&["a_one", "b_two"])).expect("only");
    assert!(some.contains("tablename IN ('a_one', 'b_two')"), "got {some}");
    assert!(some.contains(&format!("tablename <> '{TEMPLATE_READY_TABLE}'")), "marker must stay excluded");

    let none = seed_where_clause(SeedSource::Only(&[])).expect("empty allowlist");
    assert_eq!(none, "1 = 0", "an empty allowlist must select no table at all");

    let rejected = seed_where_clause(SeedSource::Only(&["users; DROP SCHEMA public CASCADE"]));
    assert!(rejected.is_err(), "a non-identifier table name must be refused, got {rejected:?}");
}

/// `SeedSource::Only` must differ from `Everything` in exactly one way: the
/// rows phase 1b copies. This drives both modes over one template whose
/// baseline has a seeded table, an empty table, and a seeded table that is
/// deliberately left out of the allowlist — the three cases that matter —
/// and compares row counts per table.
///
/// The allowlist clone must contain the allowlisted seed, must still have
/// the structure (and zero rows) of the empty table, and must NOT contain
/// the seed of the excluded table. That last case is what fails if the
/// parameter is ignored and phase 1b copies everything regardless.
#[tokio::test]
async fn allowlist_clone_copies_only_the_allowlisted_rows() {
    require_db!(url);
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_seed_in_allowlist (id bigint PRIMARY KEY, label text NOT NULL);
INSERT INTO unify_seed_in_allowlist (id, label) VALUES (1, 'seeded');
CREATE TABLE IF NOT EXISTS unify_seed_outside_allowlist (id bigint PRIMARY KEY, label text NOT NULL);
INSERT INTO unify_seed_outside_allowlist (id, label) VALUES (1, 'seeded');
CREATE TABLE IF NOT EXISTS unify_seed_empty (id bigint PRIMARY KEY, label text NOT NULL);
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    const ALLOWLIST: &[&str] = &["unify_seed_in_allowlist", "unify_seed_empty"];
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");

    let mut schemas = Vec::new();
    for (suffix, seeds) in [("all", SeedSource::Everything), ("only", SeedSource::Only(ALLOWLIST))] {
        let schema = format!("unify_seed_{suffix}_{}", uuid::Uuid::new_v4().as_simple());
        let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
        sqlx::query(safe(format!(r#"CREATE SCHEMA "{schema}""#))).execute(&pool).await.expect("create clone schema");
        sqlx::query(safe(format!(r#"SET search_path TO "{schema}", public"#))).execute(&pool).await.expect("set path");
        clone_schema_from_template(&pool, &schema, &template, seeds).await.expect("clone");
        schemas.push(schema);
    }

    // Row count per table, for the three tables the two modes can disagree on.
    let mut rows = Vec::new();
    for schema in &schemas {
        let mut per_table = Vec::new();
        for table in ["unify_seed_in_allowlist", "unify_seed_outside_allowlist", "unify_seed_empty"] {
            let n: i64 = sqlx::query_scalar(safe(format!("SELECT count(*) FROM \"{schema}\".\"{table}\"")))
                .fetch_one(&pool)
                .await
                .unwrap_or_else(|e| panic!("count {schema}.{table}: {e}"));
            per_table.push((table.to_string(), n));
        }
        rows.push(per_table);
    }
    let (full, allowlisted) = (rows.remove(0), rows.remove(0));

    assert_eq!(
        full,
        vec![
            ("unify_seed_in_allowlist".to_string(), 1),
            ("unify_seed_outside_allowlist".to_string(), 1),
            ("unify_seed_empty".to_string(), 0),
        ],
        "`Everything` must reproduce every seeded baseline row"
    );
    assert_eq!(
        allowlisted,
        vec![
            ("unify_seed_in_allowlist".to_string(), 1),
            ("unify_seed_outside_allowlist".to_string(), 0),
            ("unify_seed_empty".to_string(), 0),
        ],
        "`Only` must copy the allowlisted seed, still create the unlisted table's structure, \
             and NOT copy the unlisted table's rows"
    );

    // The unlisted table still exists in the allowlist clone — only its rows
    // were withheld. Without this the assertion above would also pass for a
    // clone that lost the table entirely.
    let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(format!("{}.unify_seed_outside_allowlist", schemas[1]))
        .fetch_one(&pool)
        .await
        .expect("to_regclass");
    assert!(exists, "the allowlist must restrict ROWS, not the table inventory");

    for schema in schemas {
        let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
    }
}

/// Phase 1c must leave a table the allowlist emptied at a sequence position
/// that a default-id insert can use. The design review flagged this as the
/// one inferred (unmeasured) consequence of restricting phase 1b; measured
/// on 2026-09-14: `max_id` is 0, the sequence stays at `NULL / is_called =
/// false`, and the first default-id insert returns 1.
#[tokio::test]
async fn allowlist_clone_can_insert_into_a_table_it_emptied() {
    require_db!(url);
    // `bigserial`, not `GENERATED BY DEFAULT AS IDENTITY`: the production
    // baseline binds serial columns to sequences, and it is that
    // `nextval('<template>.<seq>')` default which phase 1c has to rebind.
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_seed_refill (id bigserial PRIMARY KEY, label text NOT NULL);
INSERT INTO unify_seed_refill (id, label) VALUES (1, 'seeded');
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    let schema = format!("unify_refill_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{schema}""#))).execute(&pool).await.expect("create clone schema");
    sqlx::query(safe(format!(r#"SET search_path TO "{schema}", public"#))).execute(&pool).await.expect("set path");

    clone_schema_from_template(&pool, &schema, &template, SeedSource::Only(&[])).await.expect("structure-only clone");

    // Prove the allowlist actually emptied the table, so the insert below is
    // testing the emptied case and not a clone that quietly kept the row.
    let rows: i64 = sqlx::query_scalar(safe(format!("SELECT count(*) FROM \"{schema}\".unify_seed_refill")))
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(rows, 0, "an empty allowlist must copy no rows, so this table must be empty");

    // Pre-mutation evidence this test can fail: with `SeedSource::Everything`
    // the same table holds `id = 1` and the insert below would still be fine
    // (the sequence advances to 2), so the discriminating case is the empty
    // one — a clone sequence that had *not* been advanced would be at the
    // template's position and this insert would collide with nothing but
    // would return 2 if the template's sequence leaked in.
    let id: i64 = sqlx::query_scalar(safe(format!(
        "INSERT INTO \"{schema}\".unify_seed_refill (label) VALUES ('fresh') RETURNING id"
    )))
    .fetch_one(&pool)
    .await
    .expect("a default-id insert into an emptied table must not collide");
    assert_eq!(id, 1, "the emptied table's sequence must start at 1, not inherit the template's position");

    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
}

/// The pooled-schema path's failure mode, reproduced and then closed.
///
/// `TRUNCATE ... RESTART IDENTITY` puts every sequence back at 1 without
/// resetting `is_called`, and the re-seed that follows copies rows whose
/// explicit ids start at 1. A default-id insert then returns 1 and collides.
/// [`advance_schema_sequences`] is what makes the reused schema agree with a
/// fresh clone.
#[tokio::test]
async fn reusing_a_schema_reseeds_its_sequences() {
    require_db!(url);
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_reseed (id bigserial PRIMARY KEY, label text NOT NULL);
INSERT INTO unify_reseed (id, label) VALUES (1, 'seeded'), (2, 'seeded');
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    let schema = format!("unify_reseed_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{schema}""#))).execute(&pool).await.expect("create clone schema");
    sqlx::query(safe(format!(r#"SET search_path TO "{schema}", public"#))).execute(&pool).await.expect("set path");
    clone_schema_from_template(&pool, &schema, &template, SeedSource::Everything).await.expect("clone");
    // A fresh clone already works, so the failure below is specific to reuse.
    let cloned_id: i64 =
        sqlx::query_scalar(safe(format!("INSERT INTO \"{schema}\".unify_reseed (label) VALUES ('x') RETURNING id")))
            .fetch_one(&pool)
            .await
            .expect("a fresh clone must serve a default-id insert");
    assert_eq!(cloned_id, 3, "phase 1c advances the fresh clone past the 2 copied rows");

    // The clone's sequence must be the column's serial sequence. Without
    // `OWNED BY` this is NULL and `TRUNCATE ... RESTART IDENTITY` silently
    // leaves the sequence where it was, which is what made a reused schema
    // keep stale positions (measured: an unowned sequence stayed at 42 while
    // an owned one reset to 1).
    let owned_by_column: Option<String> = sqlx::query_scalar("SELECT pg_get_serial_sequence($1, $2)")
        .bind(format!("{schema}.unify_reseed"))
        .bind("id")
        .fetch_one(&pool)
        .await
        .expect("pg_get_serial_sequence");
    assert_eq!(
        owned_by_column.as_deref(),
        Some(format!("{schema}.unify_reseed_id_seq").as_str()),
        "the clone's sequence must be OWNED BY the clone's column, or RESTART IDENTITY \
             will not reset it"
    );

    // Now replay the reuse path: truncate with identity restart, then copy
    // the template's rows back (explicit ids 1 and 2).
    sqlx::query(safe(format!(r#"TRUNCATE TABLE "{schema}".unify_reseed RESTART IDENTITY CASCADE"#)))
        .execute(&pool)
        .await
        .expect("truncate");
    let after_truncate: (i64, bool) =
        sqlx::query_as(safe(format!("SELECT last_value, is_called FROM \"{schema}\".unify_reseed_id_seq")))
            .fetch_one(&pool)
            .await
            .expect("read sequence after truncate");
    assert_eq!(after_truncate, (1, false), "OWNED BY must make RESTART IDENTITY actually reset the sequence");

    sqlx::query(safe(format!(r#"INSERT INTO "{schema}".unify_reseed SELECT * FROM "{template}".unify_reseed"#)))
        .execute(&pool)
        .await
        .expect("re-seed");

    // Precondition AND evidence in one statement: with the sequence back at 1
    // while the re-seeded rows carry ids 1 and 2, a default-id insert must
    // collide. If it ever succeeds, the repair below may be unnecessary.
    let naive: Result<i64, sqlx::Error> =
        sqlx::query_scalar(safe(format!("INSERT INTO \"{schema}\".unify_reseed (label) VALUES ('y') RETURNING id")))
            .fetch_one(&pool)
            .await;
    assert!(naive.is_err(), "the re-seeded rows must collide with a sequence that is back at 1");

    advance_schema_sequences(&pool, &schema).await.expect("advance sequences");
    let repaired: i64 =
        sqlx::query_scalar(safe(format!("INSERT INTO \"{schema}\".unify_reseed (label) VALUES ('z') RETURNING id")))
            .fetch_one(&pool)
            .await
            .expect("after advancing, the default-id insert must succeed");
    assert_eq!(repaired, 3, "the sequence must resume after the highest copied id");

    // Idempotent: running it again must not rewind or skip.
    advance_schema_sequences(&pool, &schema).await.expect("advance sequences twice");
    let again: i64 =
        sqlx::query_scalar(safe(format!("INSERT INTO \"{schema}\".unify_reseed (label) VALUES ('w') RETURNING id")))
            .fetch_one(&pool)
            .await
            .expect("advancing twice must stay safe");
    assert_eq!(again, 4, "a second advance must not rewind the sequence");

    let rejected = advance_schema_sequences(&pool, "no; DROP SCHEMA public CASCADE").await;
    assert!(rejected.is_err(), "a non-identifier schema name must be refused, got {rejected:?}");

    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
}

#[tokio::test]
async fn clone_matches_template_inventory() {
    require_db!(url);
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_parent (id bigint PRIMARY KEY);
CREATE TABLE IF NOT EXISTS unify_child (
    id bigint PRIMARY KEY,
    parent_id bigint REFERENCES unify_parent(id)
);
CREATE OR REPLACE VIEW unify_view AS SELECT id FROM unify_parent;
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    let schema = format!("unify_clone_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{schema}""#))).execute(&pool).await.expect("create clone schema");
    sqlx::query(safe(format!(r#"SET search_path TO "{schema}", public"#))).execute(&pool).await.expect("set path");

    clone_schema_from_template(&pool, &schema, &template, SeedSource::Everything).await.expect("clone");

    let counts: (i64, i64, i64) = sqlx::query_as(
        r#"
            SELECT
              (SELECT count(*) FROM pg_tables WHERE schemaname = $1),
              (SELECT count(*) FROM pg_constraint c
                 JOIN pg_class r ON r.oid = c.conrelid
                 JOIN pg_namespace n ON n.oid = r.relnamespace
                WHERE n.nspname = $1 AND c.contype = 'f'),
              (SELECT count(*) FROM pg_views WHERE schemaname = $1)
            "#,
    )
    .bind(&schema)
    .fetch_one(&pool)
    .await
    .expect("counts");
    assert_eq!(counts.0, 2, "two tables expected");
    assert_eq!(counts.1, 1, "the FK must be replayed (LIKE does not copy FKs)");
    assert_eq!(counts.2, 1, "the view must be replayed");

    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
}

/// Cloning from a template that does not exist must be an `Err`, never a
/// vacuous `Ok`.
///
/// A view that reads another view must be replayed *after* it.
///
/// The recursive CTE's `depth` counts an object's transitive dependencies
/// (the leaves), so ordering ascending created `unify_outer_mv` before
/// `unify_inner_mv` existed in the clone. The stripped, unqualified
/// reference then bound to whatever the shared `public` schema happened to
/// hold — or failed outright when `public` lacked it.
#[tokio::test]
async fn clone_creates_dependent_views_in_dependency_order() {
    require_db!(url);
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_leaf_tbl (id bigint PRIMARY KEY, n int);
CREATE MATERIALIZED VIEW unify_inner_mv AS SELECT id FROM unify_leaf_tbl;
CREATE MATERIALIZED VIEW unify_outer_mv AS SELECT id FROM unify_inner_mv;
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    let clone = format!("unify_order_clone_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("admin pool");
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(&admin).await;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{clone}""#))).execute(&admin).await.expect("create clone schema");
    sqlx::query(safe(format!(r#"SET search_path TO "{clone}", public"#))).execute(&pool).await.expect("set path");

    clone_schema_from_template(&pool, &clone, &template, SeedSource::Everything).await.expect("clone");

    // `pg_get_viewdef` strips the template qualifier, so a correct clone's
    // outer matview must depend on the clone's own inner matview...
    let same_schema: i64 = sqlx::query_scalar(
        r#"
            SELECT count(*)
            FROM pg_depend d
            JOIN pg_rewrite w ON w.oid = d.objid
            JOIN pg_class c ON c.oid = w.ev_class
            JOIN pg_namespace cn ON cn.oid = c.relnamespace
            JOIN pg_class ref ON ref.oid = d.refobjid
            JOIN pg_namespace rn ON rn.oid = ref.relnamespace
            WHERE cn.nspname = $1 AND c.relname = 'unify_outer_mv'
              AND rn.nspname = $1 AND ref.relname = 'unify_inner_mv'
            "#,
    )
    .bind(&clone)
    .fetch_one(&admin)
    .await
    .expect("same-schema dependency count");
    assert_eq!(same_schema, 1, "unify_outer_mv must bind to the clone's own unify_inner_mv");

    // ...and must not reach across into the shared `public` schema.
    let cross_schema: i64 = sqlx::query_scalar(
        r#"
            SELECT count(*)
            FROM pg_depend d
            JOIN pg_rewrite w ON w.oid = d.objid
            JOIN pg_class c ON c.oid = w.ev_class
            JOIN pg_namespace cn ON cn.oid = c.relnamespace
            JOIN pg_class ref ON ref.oid = d.refobjid
            JOIN pg_namespace rn ON rn.oid = ref.relnamespace
            WHERE cn.nspname = $1 AND c.relname = 'unify_outer_mv' AND rn.nspname <> $1
            "#,
    )
    .bind(&clone)
    .fetch_one(&admin)
    .await
    .expect("cross-schema dependency count");
    assert_eq!(cross_schema, 0, "the clone's matview must not depend on objects outside the clone");

    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(&admin).await;
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#))).execute(&admin).await;
}
