//! 分区表克隆的回归测试。
//!
//! STO-34b 把 `events` 分区化后，`LIKE ... INCLUDING ALL` 不复制分区关系，
//! 而 PG 会为分区被引用表自动生成外键子克隆（`pg_constraint.conparentid <> 0`）。
//! 子克隆一旦被当作独立外键重放，就会指向克隆里空的 `_pN` 普通表，
//! 使任何引用行的写入失败。phase 2 只重放父外键，这里正反两向验证。

use super::*;

/// 分区被引用表上的外键，PG 会为每个分区自动生成一份子克隆
/// （`pg_constraint.conparentid <> 0`）。`LIKE ... INCLUDING ALL` 不复制
/// 分区关系，克隆里的父表是普通表、`_pN` 是空普通表，所以子克隆一旦被
/// 当成独立外键重放，就变成指向空表的外键：任何引用行的写入都必然
/// 失败（STO-34b 把 `events` 分区化后 `event_search` 的真实故障）。
/// phase 2 只重放父外键。
#[tokio::test]
async fn clone_does_not_replay_partition_child_foreign_keys() {
    let Some(url) = test_database_url() else {
        return;
    };
    let baseline = r#"
CREATE TABLE IF NOT EXISTS unify_part_parent (id text PRIMARY KEY, v text)
    PARTITION BY HASH (id);
CREATE TABLE IF NOT EXISTS unify_part_p0 PARTITION OF unify_part_parent
    FOR VALUES WITH (MODULUS 2, REMAINDER 0);
CREATE TABLE IF NOT EXISTS unify_part_p1 PARTITION OF unify_part_parent
    FOR VALUES WITH (MODULUS 2, REMAINDER 1);
CREATE TABLE IF NOT EXISTS unify_part_child (id text PRIMARY KEY, pid text,
    CONSTRAINT fk_unify_part_child_parent FOREIGN KEY (pid)
        REFERENCES unify_part_parent (id) ON DELETE CASCADE);
"#;
    let template = ensure_template_schema(&url, baseline).await.expect("template");
    let schema = format!("unify_part_{}", uuid::Uuid::new_v4().as_simple());
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let _ =
        sqlx::query(sqlx::AssertSqlSafe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
    sqlx::query(sqlx::AssertSqlSafe(format!(r#"CREATE SCHEMA "{schema}""#)))
        .execute(&pool)
        .await
        .expect("create clone schema");
    sqlx::query(sqlx::AssertSqlSafe(format!(r#"SET search_path TO "{schema}", public"#)))
        .execute(&pool)
        .await
        .expect("set path");

    // 前置：模板里确实存在分区子克隆，否则本测试测不到任何东西。
    let template_child_clones: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE connamespace = $1::regnamespace AND conparentid <> 0",
    )
    .bind(&template)
    .fetch_one(&pool)
    .await
    .expect("template child clones");
    assert!(template_child_clones >= 2, "template must carry partition child FK clones");

    clone_schema_from_template(&pool, &schema, &template, SeedSource::Everything).await.expect("clone");

    let clone_child_clones: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE connamespace = $1::regnamespace AND conparentid <> 0",
    )
    .bind(&schema)
    .fetch_one(&pool)
    .await
    .expect("clone child clones");
    assert_eq!(clone_child_clones, 0, "the clone has no partitions, so it must carry no child FK clones");

    // 引用一行父表的子行必须能写入：指向空 `_pN` 表的多余外键会让它失败。
    sqlx::query("INSERT INTO unify_part_parent (id, v) VALUES ('a', 'x')").execute(&pool).await.expect("parent insert");
    let inserted = sqlx::query("INSERT INTO unify_part_child (id, pid) VALUES ('c', 'a')")
        .execute(&pool)
        .await
        .expect("child row referencing the parent must be accepted");
    assert_eq!(inserted.rows_affected(), 1);

    let _ =
        sqlx::query(sqlx::AssertSqlSafe(format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))).execute(&pool).await;
}

/// The inventory query used to fabricate one row per name via
/// `SELECT unnest(ARRAY[$1, $2])`, regardless of whether those schemas
/// existed. Both of `validate_clone`'s `find` guards were therefore dead
/// code, and a missing template produced `0/0` on both sides — the exact
/// silent-fallback-to-`public` condition the validation exists to catch.
#[tokio::test]
async fn clone_from_missing_schema_or_template_is_an_error() {
    let Some(url) = test_database_url() else {
        return;
    };
    let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("pool");
    let missing_template = format!("unify_absent_template_{}", uuid::Uuid::new_v4().as_simple());
    let clone = format!("unify_absent_clone_{}", uuid::Uuid::new_v4().as_simple());

    // Neither side exists: the catalog-sourced inventory has no rows at all,
    // so the clone guard must fire instead of comparing 0 against 0.
    let error = clone_schema_from_template(&pool, &clone, &missing_template, SeedSource::Everything)
        .await
        .expect_err("cloning from a nonexistent template must not report success");
    assert!(error.contains("is not visible"), "unexpected error: {error}");

    // The clone schema exists but is empty and the template is absent: the
    // exact 0/0 case the fabricated inventory used to accept.
    sqlx::query(sqlx::AssertSqlSafe(format!(r#"CREATE SCHEMA "{clone}""#)))
        .execute(&pool)
        .await
        .expect("create empty clone");
    let error = clone_schema_from_template(&pool, &clone, &missing_template, SeedSource::Everything)
        .await
        .expect_err("a nonexistent template must be rejected even for an empty clone");
    assert!(error.contains("template schema"), "unexpected error: {error}");

    let _ =
        sqlx::query(sqlx::AssertSqlSafe(format!(r#"DROP SCHEMA IF EXISTS "{clone}" CASCADE"#))).execute(&pool).await;
}
