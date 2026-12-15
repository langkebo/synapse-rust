use super::*;

#[tokio::test]
async fn baseline_satisfies_the_schema_health_checks() {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();

    let result = run_schema_health_check(&pool, false).await.expect("health check must run");

    assert!(result.missing_tables.is_empty(), "baseline is missing tables: {:?}", result.missing_tables);
    assert!(result.missing_columns.is_empty(), "baseline is missing columns: {:?}", result.missing_columns);
    // D-80 修好后（`clone_table_chunk_statement` 的 phase 1e 还原 PK/UNIQUE/EXCLUDE 约束名，
    // `validate_clone` 也改为比索引名字集合），隔离 clone 与模板/`public` 同形，
    // 因此这里可以断言真正的不变量 —— 修复前这条断言必红（实测 5 组约束索引被改名）。
    assert!(result.missing_indexes.is_empty(), "baseline is missing indexes: {:?}", result.missing_indexes);
    // STO-09：完整性约束与 NOT NULL 也必须由真 baseline 全部满足，否则新检查只是空转。
    assert!(
        result.missing_constraints.is_empty(),
        "baseline is missing core constraints: {:?}",
        result.missing_constraints
    );
    assert!(
        result.nullable_core_columns.is_empty(),
        "baseline has nullable core columns: {:?}",
        result.nullable_core_columns
    );
    let expected_physical =
        baseline_tables().len() as i64 + crate::migration_checks::BASELINE_PARTITION_CHILD_TABLES as i64;
    assert!(
        result.baseline_drift.abs() <= 10,
        "baseline drift too large: {} (baseline {} vs actual {})",
        result.baseline_drift,
        expected_physical,
        result.baseline_drift + expected_physical
    );
}

/// 反向自证：换成一张不存在的表后必须**变红**（否则上面那条断言只是空转）。
#[tokio::test]
async fn missing_table_is_reported() {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();

    let missing = check_missing_tables(&pool, &["definitely_not_a_table_xyz"]).await.expect("query must run");
    assert_eq!(missing, vec!["definitely_not_a_table_xyz".to_string()]);
}

/// STO-09 反向自证：不存在 / 类型不符的约束都必须被报出来，否则
/// `missing_constraints` 恒为空。合成一条用例，避免新增重复的测试骨架。
#[tokio::test]
async fn constraint_checks_report_missing_and_wrong_type() {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();

    let missing = check_missing_constraints(
        &pool,
        &[("users", "definitely_not_a_constraint_xyz", 'p'), ("users", "pk_users", 'f')],
    )
    .await
    .expect("query must run");
    assert_eq!(
        missing,
        vec![
            "users.definitely_not_a_constraint_xyz (expected type 'p')".to_string(),
            "users.pk_users (expected type 'f')".to_string(),
        ]
    );
}

/// STO-09 反向自证：可空列与被整列删掉都必须被识别（`LEFT JOIN` 分支不能静默通过）。
#[tokio::test]
async fn nullable_core_columns_report_nullable_and_missing() {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();

    let issues =
        check_nullable_core_columns(&pool, &[("users", "password_hash"), ("users", "definitely_not_a_column_xyz")])
            .await
            .expect("query must run");
    assert_eq!(
        issues,
        vec!["users.password_hash (nullable)".to_string(), "users.definitely_not_a_column_xyz (missing)".to_string()]
    );
}
