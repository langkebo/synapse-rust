use super::*;

/// `validate_clone`'s inventory comparison must reject an incomplete clone.
///
/// The review proved the comparison had **zero** coverage: disabling it left
/// all 13 `test_isolation` tests passing, because every other test only
/// asserted a *successful* clone of a complete template. This test makes the
/// clone deliberately short — first a baseline table, then a sequence — and
/// asserts the validator returns `Err` with both counts. Making the
/// comparison unconditional again turns this test red.
#[tokio::test]
async fn validate_clone_rejects_an_incomplete_clone() {
    require_db!(url);
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_short_a (id BIGSERIAL PRIMARY KEY);
CREATE TABLE IF NOT EXISTS unify_short_b (id bigint PRIMARY KEY);
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("admin pool");

    // Missing table: the tables count must mismatch.
    let (pool_a, clone_a) = make_validated_clone(&url, &admin, &template).await;
    sqlx::query(safe(format!(r#"DROP TABLE "{clone_a}".unify_short_b"#))).execute(&pool_a).await.expect("drop table");
    let error = validate_clone(&pool_a, &clone_a, &template)
        .await
        .expect_err("validate_clone must reject a clone missing a baseline table");
    assert!(error.contains(&clone_a) && error.contains("incomplete"), "unexpected error: {error}");
    assert!(error.contains("tables 1/2"), "the error must report both table counts, got: {error}");

    // Missing sequence: the sequences count must mismatch. `CASCADE` is
    // required precisely because the clone's own default now depends on its
    // own sequence (phase 1c); it drops the default, not the column.
    let (pool_b, clone_b) = make_validated_clone(&url, &admin, &template).await;
    sqlx::query(safe(format!(r#"DROP SEQUENCE "{clone_b}".unify_short_a_id_seq CASCADE"#)))
        .execute(&pool_b)
        .await
        .expect("drop sequence");
    let error = validate_clone(&pool_b, &clone_b, &template)
        .await
        .expect_err("validate_clone must reject a clone missing a baseline sequence");
    assert!(error.contains("sequences 0/1"), "the error must report both sequence counts, got: {error}");

    for (pool, clone) in [(&pool_a, &clone_a), (&pool_b, &clone_b)] {
        let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(pool).await;
    }
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#))).execute(&admin).await;
}

/// A hung advisory-lock holder must not stall every later test process.
///
/// `pg_advisory_lock` waits forever and the pool's `acquire_timeout` only
/// bounds *acquiring a connection*, not a lock wait on one already held, so
/// the try-lock polling in `acquire_template_lock` is the only bound. This
/// test holds the lock on a separate session and asserts the wait gives up
/// promptly with an error naming the key, and that the timed-out
/// acquisition did not build the template.
#[tokio::test]
async fn template_lock_wait_is_bounded_and_reports_the_key() {
    require_db!(url);
    let holder = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("holder pool");
    // Other DB tests in the same process build their templates under the
    // same session-scoped lock, so this may have to wait. Take it with a
    // blocking `pg_advisory_lock` under a client-side deadline: the server
    // owns the wait (a real condition), instead of polling with a fixed
    // `sleep` window that flakes on a loaded machine.
    tokio::time::timeout(
        Duration::from_secs(30),
        sqlx::query("SELECT pg_advisory_lock($1)").bind(TEMPLATE_ADVISORY_LOCK_KEY).execute(&holder),
    )
    .await
    .expect("the probe must eventually be able to take the template advisory lock")
    .expect("take the advisory lock for the test");

    let probe_baseline = "CREATE TABLE IF NOT EXISTS unify_lock_probe (id bigint PRIMARY KEY);";
    let started = std::time::Instant::now();
    let result = ensure_template_schema_with_lock_timeout(&url, probe_baseline, Duration::from_millis(150)).await;
    let elapsed = started.elapsed();

    let unlocked: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
        .bind(TEMPLATE_ADVISORY_LOCK_KEY)
        .fetch_one(&holder)
        .await
        .expect("release the advisory lock");
    assert!(unlocked, "the probe must still own the lock it took");

    let error = result.expect_err("a held template lock must not block forever");
    assert!(error.contains("timed out"), "the timeout error must say so, got: {error}");
    assert!(error.contains("0x53594e4150535445"), "the timeout error must name the advisory-lock key, got: {error}");
    assert!(elapsed < Duration::from_secs(10), "the wait must be bounded by the injected 150ms, took {elapsed:?}");

    let probe_template = template_schema_name(probe_baseline);
    let built: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)")
        .bind(&probe_template)
        .fetch_one(&holder)
        .await
        .expect("probe template lookup");
    assert!(!built, "a timed-out acquisition must not build the template");
}
