//! Pooled-schema reset regression: a recycled schema must survive a default-id
//! insert into a table the pool re-seeds.
//!
//! Split out of `lib.rs` (2026-11-22) for the same reason as
//! `db_schema_pool_tests`: that file is grandfathered under a fixed line ceiling
//! in the file-size ratchet, and this module only drives the pool helpers.

use crate::db_isolation;

/// A schema the pool recycles must be able to serve a default-id insert into
/// a table the pool re-seeds.
///
/// The cycle is `TRUNCATE ... RESTART IDENTITY CASCADE` (every sequence back
/// to 1) followed by copying the reference rows back from the template — rows
/// whose explicit ids start at 1. That combination used to leave
/// `server_media_quota_id_seq` at 1 while a row already held `id = 1`, so the
/// next default-id insert died on
/// `duplicate key value violates unique constraint "server_media_quota_pkey"`.
///
/// The cycle is driven **directly** rather than by acquiring twice: a first
/// acquisition usually *clones* (which advances the sequences as part of the
/// clone), so it would pass even with the repair removed — measured, and the
/// reason this test calls the reset path explicitly.
#[tokio::test]
async fn pooled_schema_can_insert_into_a_reseeded_table() {
    if std::env::var("TEST_DATABASE_URL").is_err() {
        eprintln!(
            "SKIPPING pooled_schema_can_insert_into_a_reseeded_table: TEST_DATABASE_URL is unset, so this \
             proves nothing."
        );
        return;
    }
    // `TEST_DB_ISOLATION=database` hands each test a whole fresh database
    // (`acquire_pooled_schema` → `db_isolation::prepare_pool`), so there is no
    // pooled schema and nothing is reset between tests. Running this test anyway
    // compares the base database's empty `public` schema against the template
    // and reports bogus structure drift.
    if db_isolation::enabled() {
        eprintln!(
            "SKIPPING pooled_schema_can_insert_into_a_reseeded_table: TEST_DB_ISOLATION=database gives \
             every test its own database, so there is no pooled schema to reset."
        );
        return;
    }
    let leased = crate::acquire_pooled_schema().await.expect("pooled schema");
    let pool: &sqlx::PgPool = &leased.pool;
    let schema_name: String =
        sqlx::query_scalar("SELECT current_schema()").fetch_one(pool).await.expect("current_schema");

    // Drive the pool's reset path explicitly. This is the code under test.
    let database_url = crate::resolve_test_database_url().await.expect("database url");
    let template_name = crate::get_template_schema_name(&database_url).await.expect("template");
    let admin = sqlx::PgPool::connect(&database_url).await.expect("admin pool");
    crate::truncate_and_reseed_schema(admin.clone(), &database_url, &schema_name, &template_name)
        .await
        .expect("reset the pooled schema");

    // One statement: the precondition (the re-seed copied the row with
    // id = 1) and the regression (a default-id insert must not collide with
    // it, so it must land above it).
    let (seeded_count, lowest_seeded, new_id): (i64, Option<i64>, i64) = sqlx::query_as(
        "WITH seeded AS (SELECT count(*) AS n, min(id) AS lo FROM server_media_quota), \
              ins AS (INSERT INTO server_media_quota \
                      (max_storage_bytes, max_file_size_bytes, max_files_count, \
                       current_storage_bytes, current_files_count, \
                       alert_threshold_percent, updated_ts) \
                      VALUES (1, 1, 1, 0, 0, 80, 0) RETURNING id) \
         SELECT seeded.n, seeded.lo, ins.id FROM seeded, ins",
    )
    .fetch_one(pool)
    .await
    .expect(
        "a default-id insert into a re-seeded table must not collide — the reset must advance the \
         sequences past the rows it copied back",
    );
    assert!(
        seeded_count > 0 && lowest_seeded == Some(1),
        "precondition: the re-seed must have copied a row with id = 1, got count={seeded_count} \
         lowest={lowest_seeded:?}"
    );
    assert!(new_id > 1, "the re-seeded row already owns id = 1, so the insert must land above it");

    admin.close().await;
}

/// The structure comparison keeps catching real drift.
///
/// The inventory deliberately expects fewer constraints than the template has
/// (a referenced partition's child foreign keys are never replayed into a
/// clone), so this pins the other direction: a constraint a test leaves behind
/// still makes the reset refuse the schema.
#[tokio::test]
async fn a_constraint_left_behind_by_a_test_is_reported_as_drift() {
    if std::env::var("TEST_DATABASE_URL").is_err() || db_isolation::enabled() {
        eprintln!("SKIPPING: needs a pooled schema (TEST_DATABASE_URL set, TEST_DB_ISOLATION != database)");
        return;
    }
    let leased = crate::acquire_pooled_schema().await.expect("pooled schema");
    let schema_name: String =
        sqlx::query_scalar("SELECT current_schema()").fetch_one(&*leased.pool).await.expect("current_schema");
    sqlx::query("ALTER TABLE server_media_quota ADD CONSTRAINT zz_drift_probe UNIQUE (updated_ts)")
        .execute(&*leased.pool)
        .await
        .expect("inject a constraint the template does not have");

    let database_url = crate::resolve_test_database_url().await.expect("database url");
    let template_name = crate::get_template_schema_name(&database_url).await.expect("template");
    let admin = sqlx::PgPool::connect(&database_url).await.expect("admin pool");
    let error = crate::truncate_and_reseed_schema(admin.clone(), &database_url, &schema_name, &template_name)
        .await
        .expect_err("a schema with an extra constraint must not be reset");

    assert!(
        error.contains("structure drift") && error.contains("constraint:zz_drift_probe"),
        "the drift report must name the leftover constraint, got: {error}"
    );
    admin.close().await;
}
