use super::*;

/// 标记行刷新失败时，模板**不得**退化成"零行"状态。
///
/// 为什么这条值得单独钉：`prune_isolation_templates` 把"标记表存在但零行"解释为
/// **遗留模板、可能正在被克隆**，于是豁免它；而
/// `prune_backfills_legacy_zero_row_marker_and_spares_it` 断言"刚建好的模板至少一行"。
/// 一旦 ready 路径的刷新能把表刷成零行，这两条语义就会互相打架 —— 前者继续豁免、
/// 后者红，而真实的 pruner 会把一个**刚被请求过**的模板当成遗留物。
///
/// 实测背景（2026-10-26）：`cargo llvm-cov --workspace --lib --all-features` 下
/// `prune_backfills_legacy_zero_row_marker_and_spares_it` 失败过一次
/// （997 passed / 1 failed），而它单跑、单 crate 全量（998 passed / 7.16 s）都通过。
/// 当时的实现是 `DELETE` 与 `INSERT` 两条独立语句、各自 best-effort（失败只 warn），
/// INSERT 一失败就留下零行。
///
/// 本条用触发器让 INSERT **必然**失败，从而把"零行窗口"变成可复现的判据：
/// 事务化之后行数必须不变（删除被回滚）；退回两条独立语句则行数变 0，此断言红。
#[tokio::test]
async fn a_failing_marker_refresh_never_leaves_the_template_with_zero_marker_rows() {
    require_db!(url);
    let baseline = "CREATE TABLE IF NOT EXISTS marker_refresh_probe (id bigint PRIMARY KEY);";
    let template = template_schema_name(baseline);
    let admin = PgPoolOptions::new().max_connections(1).connect(&url).await.expect("admin pool");

    // 先清场：上一次运行若在 assert 处 panic，会留下一个**带 boom 触发器且零行**的模板，
    // 而 ready 路径会复用它 —— 那样 `rows_before > 0` 的前提就不成立了。
    // （首次实现没这步，恢复修复版后复跑直接红在这里。）
    sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#)))
        .execute(&admin)
        .await
        .expect("cleanup previous run");

    let _ = ensure_template_schema(&url, baseline).await.expect("build template");
    let count_sql = format!("SELECT count(*) FROM \"{template}\".\"{TEMPLATE_READY_TABLE}\"");
    let rows_before: i64 = sqlx::query_scalar(safe(count_sql.clone())).fetch_one(&admin).await.expect("count before");
    assert!(rows_before > 0, "前提：模板建好后必须至少有一行标记，实得 {rows_before}");

    // 让标记表的 INSERT 必然失败（trigger 在 BEFORE INSERT 上抛异常）。
    sqlx::query(safe(format!(
        r#"CREATE OR REPLACE FUNCTION "{template}"._marker_boom() RETURNS trigger
               LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'probe: marker insert must fail'; END $$"#
    )))
    .execute(&admin)
    .await
    .expect("create trigger function");
    sqlx::query(safe(format!(
        r#"CREATE TRIGGER _marker_boom BEFORE INSERT ON "{template}"."{TEMPLATE_READY_TABLE}"
               FOR EACH ROW EXECUTE FUNCTION "{template}"._marker_boom()"#
    )))
    .execute(&admin)
    .await
    .expect("create trigger");

    // ready 路径会尝试刷新标记行 —— 它**必须**仍然返回 Ok（best-effort，不能因此判模板损坏）。
    ensure_template_schema(&url, baseline).await.expect("a failed refresh must not fail the whole call");

    let rows_after: i64 = sqlx::query_scalar(safe(count_sql)).fetch_one(&admin).await.expect("count after");
    assert_eq!(
        rows_after, rows_before,
        "刷新失败必须整体回滚：行数应保持 {rows_before}，实得 {rows_after}（0 表示 DELETE 已提交、\
             模板退化成了 pruner 眼中的'遗留物'）"
    );

    let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#))).execute(&admin).await;
}

/// A concurrent prune must never drop a template that is **mid-build**.
///
/// [`prune_isolation_templates`] drops a marker-less template as an
/// interrupted build, which is only sound while every builder holds
/// [`TEMPLATE_ADVISORY_LOCK_KEY`] across its `CREATE SCHEMA` → marker
/// window. The public [`prune_stale_isolation_templates`] wrapper used to
/// prune unlocked, so this hammer — one builder racing a prune loop —
/// killed 30 of 30 builds with `relation "…_synapse_test_template_ready"
/// does not exist`; that is what made `validate_clone_rejects_an_incomplete_clone`
/// fail at random in full-suite runs. Removing the lock from the wrapper
/// turns this test red.
#[tokio::test]
async fn concurrent_pruning_does_not_drop_a_mid_build_template() {
    require_db!(url);
    let admin = PgPoolOptions::new().max_connections(2).connect(&url).await.expect("admin pool");
    let keep_sql = "CREATE TABLE IF NOT EXISTS unify_race_keep (id bigint PRIMARY KEY);";
    let keep = ensure_template_schema(&url, keep_sql).await.expect("keep template");

    let mut failures: Vec<String> = Vec::new();
    let mut built_templates: Vec<String> = vec![keep.clone()];
    for i in 0..8 {
        let baseline = format!("CREATE TABLE IF NOT EXISTS unify_race_{i} (id bigint PRIMARY KEY);");
        built_templates.push(template_schema_name(&baseline));
        let build = ensure_template_schema(&url, &baseline);
        let prune = async {
            for _ in 0..20 {
                let _ = prune_stale_isolation_templates(&admin, &keep).await;
                // sleep-reason: 时间戳铺开（让相邻模板的时间戳不同）
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let (built, ()) = tokio::join!(build, prune);
        if let Err(error) = built {
            failures.push(error);
        }
    }

    for template in &built_templates {
        let _ = sqlx::query(safe(format!(r#"DROP SCHEMA IF EXISTS "{template}" CASCADE"#))).execute(&admin).await;
    }

    assert!(
        failures.is_empty(),
        "a concurrent prune dropped a template mid-build ({} of 8): {}",
        failures.len(),
        failures.join(" | ")
    );
}
