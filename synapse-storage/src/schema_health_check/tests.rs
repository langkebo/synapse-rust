use super::*;

#[test]
fn test_health_check_result_default() {
    let result = HealthCheckResult::default();
    assert!(result.passed);
    assert!(result.missing_tables.is_empty());
}

#[test]
fn test_health_check_result_with_issues() {
    let result = HealthCheckResult {
        passed: false,
        missing_tables: vec!["users".to_string()],
        missing_columns: vec!["events.room_id".to_string()],
        missing_indexes: vec!["idx_events_room".to_string()],
        missing_constraints: vec!["users.pk_users (expected type 'p')".to_string()],
        nullable_core_columns: vec!["events.content (nullable)".to_string()],
        invalid_indexes: vec!["idx_events_room_invalid (valid=false, ready=false)".to_string()],
        repaired_indexes: vec![],
        warnings: vec!["test warning".to_string()],
        baseline_drift: 3,
        applied_migration_count: 5,
        missing_migrations: vec![20240101000001],
    };

    assert!(!result.passed);
    assert_eq!(result.missing_tables.len(), 1);
    assert_eq!(result.invalid_indexes.len(), 1);
    assert_eq!(result.baseline_drift, 3);
    assert_eq!(result.applied_migration_count, 5);
    assert_eq!(result.missing_migrations, vec![20240101000001]);
}

/// 报告渲染是「有就写、没有就整节省略」，因此必须分别覆盖两端：
/// 全部字段填充时每一节都要出现，空结果时任何一节都不许出现。
#[test]
fn test_format_detailed_report_renders_every_section_when_all_fields_are_populated() {
    let result = HealthCheckResult {
        passed: false,
        missing_tables: vec!["users".to_string()],
        missing_columns: vec!["events.room_id".to_string()],
        missing_indexes: vec!["idx_events_room".to_string()],
        missing_constraints: vec!["users.pk_users (expected type 'p')".to_string()],
        nullable_core_columns: vec!["events.content (nullable)".to_string()],
        invalid_indexes: vec![],
        repaired_indexes: vec![],
        warnings: vec!["test warning".to_string()],
        baseline_drift: 3,
        applied_migration_count: 5,
        missing_migrations: vec![20240101000001],
    };

    let report = format_detailed_report(&result);

    assert!(report.starts_with("# Database Schema Health Report\n\n"), "{report}");
    assert!(report.contains("## Status: FAILED"), "{report}");
    // metrics 表的「实际表数」= baseline + drift，两列都要写进同一行。
    let expected_actual = crate::baseline_tables::baseline_table_count() as i64
        + crate::migration_checks::BASELINE_PARTITION_CHILD_TABLES as i64
        + 3;
    assert!(report.contains(&format!("| Actual table count | {expected_actual} |")), "{report}");
    assert!(report.contains("| Baseline drift | 3 |"), "{report}");
    assert!(report.contains("| Missing tables | 1 |"), "{report}");
    assert!(report.contains("| Missing columns | 1 |"), "{report}");
    assert!(report.contains("| Missing indexes | 1 |"), "{report}");
    assert!(report.contains("| Missing constraints | 1 |"), "{report}");
    assert!(report.contains("| Nullable core columns | 1 |"), "{report}");
    assert!(report.contains("| Applied migrations | 5 |"), "{report}");
    assert!(report.contains("| Missing migrations | 1 |"), "{report}");
    // 各节内容（列表项）
    assert!(report.contains("## Missing Tables\n- users\n"), "{report}");
    assert!(report.contains("## Missing Columns\n- events.room_id\n"), "{report}");
    assert!(report.contains("## Missing Indexes\n- idx_events_room\n"), "{report}");
    assert!(report.contains("## Missing Constraints\n- users.pk_users (expected type 'p')\n"), "{report}");
    assert!(report.contains("## Nullable Core Columns\n- events.content (nullable)\n"), "{report}");
    assert!(report.contains("## Missing Migrations\n- 20240101000001\n"), "{report}");
    assert!(report.contains("## Warnings\n- test warning\n"), "{report}");
}

#[test]
fn test_format_detailed_report_omits_empty_sections() {
    let report = format_detailed_report(&HealthCheckResult::default());

    assert!(report.contains("## Status: PASSED"), "{report}");
    assert!(report.contains("| Missing tables | 0 |"), "{report}");
    // 空集合不得留下空节 —— 否则报告会被一堆无内容的标题撑长。
    for heading in [
        "## Missing Tables",
        "## Missing Columns",
        "## Missing Indexes",
        "## Missing Constraints",
        "## Nullable Core Columns",
        "## Missing Migrations",
        "## Warnings",
    ] {
        assert!(!report.contains(heading), "{heading} 不该出现在空报告里：{report}");
    }
}

#[test]
fn test_core_columns_defined() {
    assert!(CORE_COLUMNS.iter().any(|(t, c)| *t == "users" && *c == "user_id"));
    assert!(CORE_COLUMNS.iter().any(|(t, c)| *t == "events" && *c == "room_id"));
    assert!(CORE_COLUMNS.iter().any(|(t, c)| *t == "background_updates" && *c == "retry_count"));
    assert!(CORE_COLUMNS.iter().any(|(t, c)| *t == "room_retention_policies" && *c == "is_server_default"));
}

/// DB-02：核心表现在从 baseline schema 自动推导。
/// 旧测试 `test_core_tables_defined` 检查 CORE_TABLES 常量，已被移除。
/// 新测试验证 baseline 解析正确覆盖了 v10 的关键表。
#[test]
fn test_baseline_covers_known_core_tables() {
    let tables = baseline_tables();
    // 这些表在 v10 baseline 中必须出现。
    for required in &["users", "rooms", "events", "background_updates", "room_retention_policies"] {
        assert!(tables.contains(required), "baseline must contain '{required}' but it does not");
    }
}

/// 防复发守卫：`REQUIRED_INDEXES` 的每一组都必须至少有一个名字是 baseline
/// **建出来且最终留着**的索引（`CREATE INDEX` 或具名 UNIQUE/PK 约束索引），
/// 而不是"在任意一行里出现过"。
///
/// 否则每个全新库启动时都会对不存在的索引打印虚假的 `Missing indexes`
/// 警告（DB_REVIEW §14.5：`idx_events_room_id` 曾如此；同批发现的还有
/// `idx_user_threepids_medium_address`，其真实名字是约束生成的
/// `uq_user_threepids_medium_address`）。
///
/// 为什么必须要求"留着"：baseline 不是只增不改的 —— 它在 `:3390` 声明
/// `uq_room_invites_invite_code`，随后 v11-10 清理块把它 **DROP** 掉
/// （DB_REVIEW §15.3 D6）。旧版守卫只比对"声明过"的集合：把该名字加进
/// `REQUIRED_INDEXES` 时守卫会放行，而每个部署都会永远报缺索引。现在参考集来自
/// `baseline_tables::baseline_index_names()`，它已扣掉 baseline 自己删掉的名字。
#[test]
fn required_indexes_are_created_and_kept_by_baseline() {
    let baseline = crate::baseline_tables::baseline_index_names();
    let unsatisfied: Vec<&str> = REQUIRED_INDEXES
        .iter()
        .filter(|required| !required.acceptable_names.iter().any(|name| baseline.contains(name)))
        .map(|required| required.display_name)
        .collect();
    assert!(
        unsatisfied.is_empty(),
        "REQUIRED_INDEXES lists indexes no deployment will have (spurious startup warnings): {unsatisfied:?}"
    );
}

/// 防复发守卫：`CORE_CONSTRAINTS` / `CORE_NOT_NULL_COLUMNS` 里的每个名字都必须
/// 真的由 baseline 声明出来。
///
/// 与 `required_indexes_are_created_and_kept_by_baseline` 同型：一个拼错的名字会让
/// 每个部署启动时永久报"缺约束/列可空"，把真正的漂移淹没。文本检查只能拦拼写，
/// "确实建出来"由 `db_tests` 的真 baseline 往返断言。
#[test]
fn core_constraints_are_created_by_baseline() {
    let missing: Vec<&str> = CORE_CONSTRAINTS
        .iter()
        .filter(|(_, name, _)| !crate::baseline_tables::baseline_sql_contains(name))
        .map(|(_, name, _)| *name)
        .collect();
    assert!(
        missing.is_empty(),
        "CORE_CONSTRAINTS lists names the baseline never declares (spurious startup failures): {missing:?}"
    );

    let missing_columns: Vec<String> = CORE_NOT_NULL_COLUMNS
        .iter()
        .filter(|(_, column)| !crate::baseline_tables::baseline_sql_contains(column))
        .map(|(table, column)| format!("{table}.{column}"))
        .collect();
    assert!(
        missing_columns.is_empty(),
        "CORE_NOT_NULL_COLUMNS lists columns the baseline never declares: {missing_columns:?}"
    );
}

#[test]
fn test_core_constraints_structure() {
    assert!(!CORE_CONSTRAINTS.is_empty());
    for (table, name, kind) in CORE_CONSTRAINTS {
        assert!(!table.is_empty(), "CORE_CONSTRAINTS has an empty table name");
        assert!(!name.is_empty(), "CORE_CONSTRAINTS has an empty constraint name for {table}");
        assert!(matches!(*kind, 'p' | 'u' | 'f' | 'c'), "unexpected contype {kind} for {table}.{name}");
    }
    assert!(!CORE_NOT_NULL_COLUMNS.is_empty());
}

#[test]
fn test_health_check_result_all_issues() {
    let result = HealthCheckResult {
        passed: false,
        missing_tables: vec!["users".to_string(), "rooms".to_string()],
        missing_columns: vec!["events.room_id".to_string(), "users.user_id".to_string()],
        missing_indexes: vec!["idx_events_room".to_string(), "uq_users_username".to_string()],
        missing_constraints: vec!["users.pk_users (expected type 'p')".to_string()],
        nullable_core_columns: vec!["events.content (nullable)".to_string()],
        invalid_indexes: vec![
            "idx_a_invalid (valid=false, ready=false)".to_string(),
            "idx_b_invalid (valid=false, ready=true)".to_string(),
        ],
        repaired_indexes: vec![],
        warnings: vec!["test warning 1".to_string(), "test warning 2".to_string()],
        baseline_drift: 5,
        applied_migration_count: 10,
        missing_migrations: vec![20240101000001, 20240102000001],
    };

    assert!(!result.passed);
    assert_eq!(result.missing_tables.len(), 2);
    assert_eq!(result.missing_columns.len(), 2);
    assert_eq!(result.missing_indexes.len(), 2);
    // B4.3：半建索引单独计数（`passed=false` 的 critical 来源之一）
    assert_eq!(result.invalid_indexes.len(), 2);
    assert_eq!(result.warnings.len(), 2);
    assert_eq!(result.baseline_drift, 5);
    assert_eq!(result.applied_migration_count, 10);
    assert_eq!(result.missing_migrations.len(), 2);
}

#[test]
fn test_auto_repair_disabled_message() {
    assert!(!AUTO_REPAIR_DISABLED_MESSAGE.is_empty());
    assert!(AUTO_REPAIR_DISABLED_MESSAGE.contains("missing indexes"));
    assert!(AUTO_REPAIR_DISABLED_MESSAGE.contains("docker/db_migrate.sh"));
}

#[test]
fn test_core_columns_table_counts() {
    // Verify that each core table has expected columns
    let users_columns: Vec<&str> = CORE_COLUMNS.iter().filter(|(t, _)| *t == "users").map(|(_, c)| *c).collect();
    assert!(users_columns.contains(&"user_id"));
    assert!(users_columns.contains(&"username"));
    assert!(users_columns.contains(&"password_hash"));

    let events_columns: Vec<&str> = CORE_COLUMNS.iter().filter(|(t, _)| *t == "events").map(|(_, c)| *c).collect();
    assert!(events_columns.contains(&"event_id"));
    assert!(events_columns.contains(&"room_id"));
    assert!(events_columns.contains(&"sender"));
}

#[test]
fn test_required_indexes_structure() {
    // Verify REQUIRED_INDEXES has entries
    assert!(!REQUIRED_INDEXES.is_empty());

    // Verify each index has at least one acceptable name
    for idx in REQUIRED_INDEXES {
        assert!(!idx.acceptable_names.is_empty(), "Index {} has no acceptable names", idx.display_name);
        assert!(!idx.display_name.is_empty(), "Index has empty display_name");
    }
}

#[test]
fn test_required_indexes_no_duplicates() {
    // Ensure no two REQUIRED_INDEXES entries have identical acceptable_names sets
    let names: Vec<&[&str]> = REQUIRED_INDEXES.iter().map(|idx| idx.acceptable_names).collect();
    for (i, a) in names.iter().enumerate() {
        for (j, b) in names.iter().enumerate() {
            if i != j {
                assert_ne!(a, b, "Duplicate acceptable_names set at indices {} and {}", i, j);
            }
        }
    }
}

#[test]
fn test_baseline_table_count_matches_parse() {
    let tables = baseline_tables();
    let count = crate::baseline_tables::baseline_table_count();
    assert_eq!(tables.len(), count, "baseline_tables length must match baseline_table_count");
}

#[test]
fn test_baseline_table_count_is_positive() {
    let count = crate::baseline_tables::baseline_table_count();
    assert!(count > 0, "baseline_table_count must be positive");
    assert!(count >= 200, "baseline should have at least 200 tables, got {}", count);
}
