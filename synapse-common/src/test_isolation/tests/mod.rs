use super::*;

macro_rules! require_db {
    ($url:ident) => {
        let Some($url) = test_database_url() else {
            return;
        };
    };
}

mod orphan_sweep_tests;
mod partition_clone_tests;

/// Database URL for the isolation tests, or `None` for an *explicit* skip.
///
/// A DB-backed test that silently returns when `TEST_DATABASE_URL` is unset
/// reports `ok` in 0.00s and proves nothing — a false-green hazard in the
/// very module this plan is hardening. So the DB is required by default:
/// the operator must either provide `TEST_DATABASE_URL` or opt out loudly
/// with `ALLOW_SKIP_TEST_DB=1`.
fn test_database_url() -> Option<String> {
    match std::env::var("TEST_DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_) if std::env::var("ALLOW_SKIP_TEST_DB").ok().as_deref() == Some("1") => {
            eprintln!(
                "SKIPPING test_isolation DB test: TEST_DATABASE_URL is unset and \
                     ALLOW_SKIP_TEST_DB=1 was explicitly set. This test proves NOTHING without a \
                     database; the run above is not green evidence."
            );
            None
        }
        Err(_) => panic!(
            "TEST_DATABASE_URL is not set. Point it at a throwaway Postgres database (for \
                 example postgresql://synapse:...@host:5432/synapse_test), or set \
                 ALLOW_SKIP_TEST_DB=1 to skip these tests explicitly."
        ),
    }
}

/// Create a clone of `template` and assert the shared validator accepts it.
async fn make_validated_clone(url: &str, admin: &PgPool, template: &str) -> (PgPool, String) {
    let clone = format!("unify_val_clone_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(url).await.expect("pool");
    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(admin).await;
    sqlx::query(safe(format!(r#"CREATE SCHEMA "{clone}""#))).execute(&pool).await.expect("create clone schema");
    sqlx::query(safe(format!(r#"SET search_path TO "{clone}", public"#))).execute(&pool).await.expect("set path");
    clone_schema_from_template(&pool, &clone, template, SeedSource::Everything)
        .await
        .expect("a complete clone must validate");
    (pool, clone)
}

mod part1;
mod part2;
mod part3;
mod part4;
mod part5;
#[path = "prune_tests.rs"]
mod prune_tests;
