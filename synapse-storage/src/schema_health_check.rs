//! 数据库 Schema 健康检查模块
//!
//! 提供启动时的 Schema 验证，不在服务启动阶段执行运行时索引修复。
//!
//! 使用方法:
//! ```text
//! use synapse_storage::schema_health_check::run_schema_health_check;
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let pool = create_pool().await?;
//!     run_schema_health_check(&pool, false).await?;
//!     Ok(())
//! }
//! ```
//!
//! ## 设计 (DB-02)
//!
//! - **核心表清单来自 baseline schema 文件** (`migrations/00000000_unified_schema_v12.sql`)。
//!   通过 [`crate::baseline_tables`] 在编译期通过 `include_str!` 嵌入并解析，
//!   避免手工维护 200+ 张表的 `CORE_TABLES` 常量。
//! - **批量查询**：用 `ANY($1)` 或 `unnest` 一次往返而不是 N 次 (先前 C-4 优化)。
//! - **迁移完整性**：通过 [`crate::migration_checks`] 验证 `_sqlx_migrations` 表
//!   与 migrations 目录的一致性。
//! - **迁移源解析（B10，fail closed）**：迁移目录按 `SYNAPSE_MIGRATIONS_DIR`
//!   （trimmed 非空）→ `<CARGO_MANIFEST_DIR>/migrations` /
//!   `<CARGO_MANIFEST_DIR>/../migrations` → 进程 CWD 的 `./migrations` 顺序解析。
//!   解析失败、目录不可读、`.sql` 条目不可读或名字不可分类时，
//!   [`crate::migration_checks::check_migration_completeness`] 返回 `Err`，本函数
//!   随即以 `?` 传播（与缺失表/字段检查同型），启动调用方
//!   （`src/server/database.rs`）把该错误视为致命。**没有**额外的"跳过迁移源"
//!   变量：正常镜像把 `migrations/` 复制到 `/app/migrations` 且 `WORKDIR /app`，
//!   部署到别处请把 `SYNAPSE_MIGRATIONS_DIR` 指向真实目录（这是显式定位，不是
//!   绕过）；应急逃生舱仍是 `SYNAPSE_SKIP_SCHEMA_CHECK`。
//! - **Drift 警告**：实际基础表（`table_type = 'BASE TABLE'`，排除视图）数量与
//!   baseline 期望差距过大时发警告。

use sqlx::{Pool, Postgres};
use tracing::{error, info, warn};

use crate::baseline_tables::baseline_tables;
use crate::migration_checks::{check_migration_completeness, count_public_tables};

mod expectations;

use expectations::*;

/// 健康检查结果
#[derive(Debug)]
pub struct HealthCheckResult {
    /// The `passed` field.
    pub passed: bool,
    /// The `missing_tables` field.
    pub missing_tables: Vec<String>,
    /// The `missing_columns` field.
    pub missing_columns: Vec<String>,
    /// The `missing_indexes` field.
    pub missing_indexes: Vec<String>,
    /// 缺失（或类型不符）的核心完整性约束，形如 `<table>.<constraint> (expected type 'p')`。
    pub missing_constraints: Vec<String>,
    /// 核心表中被放宽为可空的列，形如 `<table>.<column>`；列缺失也会列在这里。
    pub nullable_core_columns: Vec<String>,
    /// B4.3（2026-10-15）：**半建/失效**的索引（`pg_index.indisvalid = false`）。
    ///
    /// 为什么单列一项：`CREATE INDEX CONCURRENTLY` 失败（被取消、撞唯一约束、连接断）
    /// 会**留下一个名字存在但不可用的索引** —— 所有按名字查索引的健康检查都会说"在"，
    /// 而查询实际不会用它；若是 UNIQUE 索引，**唯一性根本没有被强制**（正确性问题，
    /// 不只是慢）。此前这一项完全不可见。
    pub invalid_indexes: Vec<String>,
    /// The `repaired_indexes` field.
    pub repaired_indexes: Vec<String>,
    /// The `warnings` field.
    pub warnings: Vec<String>,
    /// DB-02 新增：baseline 与实际表数的差异（正值 = 数据库多了，负值 = 少了）
    pub baseline_drift: i64,
    /// DB-02 新增：当前数据库中已应用的迁移数量
    pub applied_migration_count: i64,
    /// DB-02 新增：缺少的迁移版本号（如果有）
    pub missing_migrations: Vec<i64>,
}

impl Default for HealthCheckResult {
    fn default() -> Self {
        Self {
            passed: true,
            missing_tables: Vec::new(),
            missing_columns: Vec::new(),
            missing_indexes: Vec::new(),
            missing_constraints: Vec::new(),
            nullable_core_columns: Vec::new(),
            invalid_indexes: Vec::new(),
            repaired_indexes: Vec::new(),
            warnings: Vec::new(),
            baseline_drift: 0,
            applied_migration_count: 0,
            missing_migrations: Vec::new(),
        }
    }
}

/// 运行完整的 Schema 健康检查
///
/// # Arguments
/// * `pool` - 数据库连接池
/// * `auto_repair` - 是否自动修复缺失的索引
///
/// # Returns
/// * `HealthCheckResult` - 健康检查结果
///
/// # Errors
/// 返回 `Err(sqlx::Error)` 有两种情形，调用方（启动路径）都把二者视为致命：
/// 数据库查询失败，或磁盘上的迁移源无法解析/读取（B10 fail closed，见
/// [`crate::migration_checks`]）。迁移源不可用**不会**退化成"空的 missing 集合"。
pub async fn run_schema_health_check(
    pool: &Pool<Postgres>,
    auto_repair: bool,
) -> Result<HealthCheckResult, sqlx::Error> {
    let mut result = HealthCheckResult::default();

    info!("Starting database schema health check...");

    // 1. 检查核心表（DB-02：从 baseline 自动推导，覆盖全部 ~200+ 张表）
    let expected_tables: &[&str] = baseline_tables();
    info!(expected_table_count = expected_tables.len(), "validating tables from baseline schema");
    result.missing_tables = check_missing_tables(pool, expected_tables).await?;
    if !result.missing_tables.is_empty() {
        result.passed = false;
        error!("Missing tables: {:?}", result.missing_tables);
    }

    // 2. 检查核心字段
    result.missing_columns = check_missing_columns(pool, CORE_COLUMNS).await?;
    if !result.missing_columns.is_empty() {
        result.passed = false;
        error!("Missing columns: {:?}", result.missing_columns);
    }

    // 2b. 检查核心完整性约束（STO-09，fail-closed）
    //
    // 此前的检查只回答"表和列在不在"，半迁移库（列在、FK/UNIQUE/CHECK 被删）会被判
    // PASSED。完整性约束缺失的后果不是"慢"，而是"能写脏"（重复账号、孤儿成员、非法
    // membership），所以与缺表/缺列同级：`passed = false`，启动路径 fail closed。
    result.missing_constraints = check_missing_constraints(pool, CORE_CONSTRAINTS).await?;
    if !result.missing_constraints.is_empty() {
        result.passed = false;
        error!("Missing constraints: {:?}", result.missing_constraints);
    }

    // 2c. 检查核心列的可空性（STO-09）
    //
    // `information_schema.columns.is_nullable = 'YES'` 既覆盖"被 ALTER 放宽为可空"，
    // 也覆盖"列整个缺失"（LEFT JOIN 后 `is_nullable` 为 NULL）——后者与 2 的缺列检查
    // 重叠是刻意的：只跑其中一条都不足以及时发现半迁移。
    result.nullable_core_columns = check_nullable_core_columns(pool, CORE_NOT_NULL_COLUMNS).await?;
    if !result.nullable_core_columns.is_empty() {
        result.passed = false;
        error!("Nullable/missing core columns: {:?}", result.nullable_core_columns);
    }

    // 3. 检查必需索引
    result.missing_indexes = check_missing_indexes(pool, REQUIRED_INDEXES).await?;
    if !result.missing_indexes.is_empty() {
        warn!("Missing indexes: {:?}", result.missing_indexes);
        result.warnings.push(AUTO_REPAIR_DISABLED_MESSAGE.to_string());

        if auto_repair {
            warn!(
                "Runtime schema index repair requested but disabled; use docker/db_migrate.sh to apply managed migrations"
            );
        }
    }

    // 4. 检查字段命名一致性（警告）
    let mut naming_issues = check_field_naming_issues(pool).await?;
    result.warnings.append(&mut naming_issues);

    // 4b. B4.3：检查**半建/失效**的索引（critical）
    //
    // 位置刻意放在缺索引检查之后、迁移完整性之前：它回答的是"索引建到一半了吗"，
    // 与"索引缺了"是两回事（前者按名字查在、实际不可用）。见 `invalid_indexes` 的注释。
    result.invalid_indexes = check_invalid_indexes(pool).await?;
    if !result.invalid_indexes.is_empty() {
        result.passed = false;
        error!(
            invalid_index_count = result.invalid_indexes.len(),
            "Invalid (half-built) indexes: {:?}", result.invalid_indexes
        );
    }

    // 5. DB-02 新增：迁移完整性检查
    //
    // B10 fail closed：迁移*源*不可解析/不可读时这里返回 Err，并以 `?` 传播出去，
    // 与上面的缺表/缺字段检查同型 —— 启动调用方把 `run_schema_health_check` 的 Err
    // 视为致命。刻意不再把它降级成 warning + 空 `missing`（那样检查是死的）。
    let (applied, missing) = check_migration_completeness(pool).await?;
    result.applied_migration_count = applied;
    result.missing_migrations = missing.clone();
    if !missing.is_empty() {
        result.passed = false;
        let preview_count = missing.len().min(10);
        error!(missing_count = missing.len(), "Missing sqlx migrations: {:?}", &missing[..preview_count]);
    }

    // 6. DB-02 新增：Drift 警告（`count_public_tables` 是物理计数，期望值要加分区子表）
    let actual_table_count = count_public_tables(pool).await?;
    let expected_physical_count = expected_tables.len() + crate::migration_checks::BASELINE_PARTITION_CHILD_TABLES;
    let drift = actual_table_count as i64 - expected_physical_count as i64;
    result.baseline_drift = drift;
    if drift.abs() > 10 {
        let msg = format!(
            "Baseline drift detected: baseline expects {} tables, database has {} (drift = {}). Investigate before trusting this report.",
            expected_physical_count, actual_table_count, drift
        );
        warn!("{}", msg);
        result.warnings.push(msg);
    }

    if !result.warnings.is_empty() {
        warn!("Schema warnings (non-critical): {} item(s)", result.warnings.len());
    }

    if result.passed {
        info!(
            tables = expected_tables.len(),
            migrations = result.applied_migration_count,
            drift = result.baseline_drift,
            "Schema health check PASSED"
        );
    } else {
        error!("Schema health check FAILED");
    }

    Ok(result)
}

/// 检查缺失的表
/// C-4: 批量查询——此前每张表一条 SELECT，30+ 张表产生 30+ 次 DB 往返。
/// 现在用 ANY($1) 一次性查出存在的表，在 Rust 侧做差集。
async fn check_missing_tables(pool: &Pool<Postgres>, expected_tables: &[&str]) -> Result<Vec<String>, sqlx::Error> {
    // R5：数组参数的元素类型必须是 owned `String`，`&[&str]` 会被宏的 `ty_match` 拒绝。
    let expected: Vec<String> = expected_tables.iter().map(|t| (*t).to_string()).collect();
    // `information_schema.tables` 是系统视图，PG 的 Describe **不给视图列透传 NOT NULL**，
    // 而该列取自 `pg_class.relname`（catalog 名，永不为 NULL）⇒ 按 R4 断言。
    let existing: Vec<String> = sqlx::query_scalar!(
        r#"SELECT table_name AS "table_name!" FROM information_schema.tables
           WHERE table_schema = current_schema() AND table_name = ANY($1)"#,
        &expected
    )
    .fetch_all(pool)
    .await?;

    let existing_set: std::collections::HashSet<&str> = existing.iter().map(|s| s.as_str()).collect();
    let missing: Vec<String> =
        expected_tables.iter().filter(|t| !existing_set.contains(*t)).map(|s| s.to_string()).collect();

    Ok(missing)
}

/// 检查缺失的字段
/// C-4: 批量查询——此前每个 (table, column) 对一条 SELECT，100+ 对产生 100+ 次 DB 往返。
/// 现在用 unnest 一次性查出所有存在的列，在 Rust 侧做差集。
async fn check_missing_columns(
    pool: &Pool<Postgres>,
    expected_columns: &[(&str, &str)],
) -> Result<Vec<String>, sqlx::Error> {
    // R5：`unnest($1::text[], …)` 的参数要用 owned `String` 数组。
    let tables: Vec<String> = expected_columns.iter().map(|(t, _)| (*t).to_string()).collect();
    let columns: Vec<String> = expected_columns.iter().map(|(_, c)| (*c).to_string()).collect();

    // `query_as!` 不构造元组（R6 ⑤）⇒ 用 `query!` 按字段读再在 Rust 侧组装。
    // `unnest(...) AS t(tbl, col)` 的两列都来自函数结果集、无关系来源（R4 ①）⇒ 断言。
    let rows = sqlx::query!(
        r#"
        SELECT t.tbl AS "tbl!", t.col AS "col!"
        FROM unnest($1::text[], $2::text[]) AS t(tbl, col)
        JOIN information_schema.columns c ON c.table_schema = current_schema()
        AND c.table_name = t.tbl AND c.column_name = t.col
        "#,
        &tables,
        &columns
    )
    .fetch_all(pool)
    .await?;

    let existing_set: std::collections::HashSet<(String, String)> = rows.into_iter().map(|r| (r.tbl, r.col)).collect();
    let missing: Vec<String> = expected_columns
        .iter()
        .filter(|(t, c)| !existing_set.contains(&(t.to_string(), c.to_string())))
        .map(|(t, c)| format!("{t}.{c}"))
        .collect();

    Ok(missing)
}

/// 检查缺失（或类型不符）的核心完整性约束。
///
/// 一次查询取回目标表上的具名约束，再与清单逐条核对：约束存在但 `contype` 不符
/// （例如主键位置被一个外键占了）与"完全不存在"同型 —— 清单要的是这条约束的语义。
async fn check_missing_constraints(
    pool: &Pool<Postgres>,
    expected: &[(&str, &str, char)],
) -> Result<Vec<String>, sqlx::Error> {
    let tables: Vec<String> = expected.iter().map(|(t, _, _)| (*t).to_string()).collect();
    let names: Vec<String> = expected.iter().map(|(_, c, _)| (*c).to_string()).collect();

    // 三列均取自 `pg_class` / `pg_constraint`（catalog 名，永不为 NULL），但 Describe
    // 不透传 NOT NULL ⇒ 按 R4 断言。
    let rows = sqlx::query!(
        r#"
        SELECT t.relname AS "table_name!", c.conname AS "constraint_name!", c.contype::text AS "contype!"
        FROM pg_constraint c
        JOIN pg_class t ON t.oid = c.conrelid
        JOIN pg_namespace n ON n.oid = t.relnamespace
        WHERE n.nspname = current_schema()
          AND t.relname = ANY($1::text[])
          AND c.conname = ANY($2::text[])
        "#,
        &tables,
        &names
    )
    .fetch_all(pool)
    .await?;

    let existing: std::collections::HashSet<(String, String, String)> =
        rows.into_iter().map(|r| (r.table_name, r.constraint_name, r.contype)).collect();

    Ok(expected
        .iter()
        .filter(|(table, constraint, kind)| {
            !existing.contains(&((*table).to_string(), (*constraint).to_string(), (*kind).to_string()))
        })
        .map(|(table, constraint, kind)| format!("{table}.{constraint} (expected type '{kind}')"))
        .collect())
}

/// 检查核心列的可空性：列缺失或被放宽为可空都算问题。
///
/// `LEFT JOIN` 是刻意的：只做 `JOIN` 的话，"列整个缺失"在这里静默通过，而
/// [`check_missing_columns`] 只覆盖 [`CORE_COLUMNS`]（不是本清单的超集）。
async fn check_nullable_core_columns(
    pool: &Pool<Postgres>,
    expected: &[(&str, &str)],
) -> Result<Vec<String>, sqlx::Error> {
    let tables: Vec<String> = expected.iter().map(|(t, _)| (*t).to_string()).collect();
    let columns: Vec<String> = expected.iter().map(|(_, c)| (*c).to_string()).collect();

    // `is_nullable` 来自信息模式视图且经 LEFT JOIN，可能为 NULL ⇒ 不加 `!`。
    let rows = sqlx::query!(
        r#"
        SELECT t.tbl AS "tbl!", t.col AS "col!", c.is_nullable AS "is_nullable"
        FROM unnest($1::text[], $2::text[]) AS t(tbl, col)
        LEFT JOIN information_schema.columns c
          ON c.table_schema = current_schema()
         AND c.table_name = t.tbl
         AND c.column_name = t.col
        WHERE c.column_name IS NULL OR c.is_nullable = 'YES'
        "#,
        &tables,
        &columns
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| match r.is_nullable.as_deref() {
            Some("YES") => format!("{}.{} (nullable)", r.tbl, r.col),
            _ => format!("{}.{} (missing)", r.tbl, r.col),
        })
        .collect())
}

/// 检查缺失的索引
/// C-4: 批量查询——此前每组索引一条 SELECT。现在收集所有可接受名称
/// 一次性查询，在 Rust 侧判断每组是否有至少一个匹配。
async fn check_missing_indexes(
    pool: &Pool<Postgres>,
    expected_indexes: &[RequiredIndex],
) -> Result<Vec<String>, sqlx::Error> {
    // Collect all acceptable index names across all groups
    let all_names: Vec<String> =
        expected_indexes.iter().flat_map(|e| e.acceptable_names.iter().copied()).map(|n| n.to_string()).collect();

    // `pg_indexes` 同为系统视图（视图列不透传 NOT NULL），而 `indexname` 取自
    // `pg_class.relname`（catalog 名，永不为 NULL）⇒ 按 R4 断言。
    let existing: Vec<String> = sqlx::query_scalar!(
        r#"SELECT indexname AS "indexname!" FROM pg_indexes
           WHERE schemaname = current_schema() AND indexname = ANY($1)"#,
        &all_names
    )
    .fetch_all(pool)
    .await?;

    let existing_set: std::collections::HashSet<&str> = existing.iter().map(|s| s.as_str()).collect();
    let missing: Vec<String> = expected_indexes
        .iter()
        .filter(|e| !e.acceptable_names.iter().any(|name| existing_set.contains(*name)))
        .map(|e| e.display_name.to_string())
        .collect();

    Ok(missing)
}

/// 检查字段命名问题（警告级别）
/// B4.3（2026-10-15）：找出**半建/失效**的索引。
///
/// `CREATE INDEX CONCURRENTLY` 失败时 PostgreSQL 会保留该索引的目录项并置
/// `indisvalid = false`（`indisready` 可能仍为 true）—— 于是：
///   * 所有"按名字查索引在不在"的检查都会说"在"（`check_missing_indexes` 就是这种）；
///   * 优化器**不会**用它 ⇒ 相关查询退化成顺序扫描；
///   * 若是 UNIQUE 索引，**唯一性没有被强制** ⇒ 正确性问题，不只是性能问题。
///
/// 因此按 critical 处理（`passed = false`，启动路径 fail closed）。
///
/// 用 `current_schema()` 限定，与同文件其它检查一致。
async fn check_invalid_indexes(pool: &Pool<Postgres>) -> Result<Vec<String>, sqlx::Error> {
    // 单列输出（`relname || ...`）以便与同文件其它检查一样用 `query_scalar!`。
    // 按 R4 约定断言非空：`relname` 取自 `pg_class`（目录名，永不为 NULL），
    // 但经连接/表达式后 Describe 不透传 NOT NULL。
    let invalid: Vec<String> = sqlx::query_scalar!(
        r#"SELECT c.relname::text || ' (valid=false, ready=' || i.indisready::text || ')' AS "entry!"
           FROM pg_index i
           JOIN pg_class c ON c.oid = i.indexrelid
           JOIN pg_namespace n ON n.oid = c.relnamespace
           WHERE (NOT i.indisvalid OR NOT i.indisready)
             AND n.nspname = current_schema()
           ORDER BY c.relname"#
    )
    .fetch_all(pool)
    .await?;

    Ok(invalid)
}

async fn check_field_naming_issues(pool: &Pool<Postgres>) -> Result<Vec<String>, sqlx::Error> {
    let mut issues = Vec::new();

    // 检查 user_threepids 的旧字段名 (已修复，检查新字段是否存在)
    // `COUNT(*)` 无关系来源、Describe 不透传 NOT NULL（R4 ①）⇒ 断言（聚合计数永不为 NULL）。
    let has_validated_at: i64 = sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "count!" FROM information_schema.columns
           WHERE table_schema = current_schema() AND table_name = 'user_threepids' AND column_name = 'validated_at'"#
    )
    .fetch_one(pool)
    .await?;

    if has_validated_at == 0 {
        issues.push("user_threepids.validated_at - field missing (should be migrated from validated_ts)".to_string());
    }

    Ok(issues)
}

/// 详细验证报告
pub async fn detailed_report(pool: &Pool<Postgres>) -> Result<String, sqlx::Error> {
    let result = run_schema_health_check(pool, false).await?;
    Ok(format_detailed_report(&result))
}

/// 把一次检查结果渲染成 Markdown 报告。
///
/// 与 [`detailed_report`] 拆开的唯一理由是**可测**：报告的每一节都由
/// `if !vec.is_empty()` 控制，而要让真实数据库同时缺表、缺列、缺索引、缺迁移
/// 几乎不可能，这些分支在拆分前没有任何测试能走到。
fn format_detailed_report(result: &HealthCheckResult) -> String {
    let mut report = String::new();
    report.push_str("# Database Schema Health Report\n\n");

    report.push_str(&format!("## Status: {}\n\n", if result.passed { "PASSED" } else { "FAILED" }));

    report.push_str("## Metrics (DB-02)\n\n");
    let expected_physical =
        crate::baseline_tables::baseline_table_count() + crate::migration_checks::BASELINE_PARTITION_CHILD_TABLES;
    report.push_str(&format!(
        "| Metric | Value |\n|--------|-------|\n| Baseline table count | {} |\n| Actual table count | {} |\n| Baseline drift | {} |\n| Missing tables | {} |\n| Missing columns | {} |\n| Missing indexes | {} |\n| Missing constraints | {} |\n| Nullable core columns | {} |\n| Applied migrations | {} |\n| Missing migrations | {} |\n\n",
        expected_physical,
        expected_physical as i64 + result.baseline_drift,
        result.baseline_drift,
        result.missing_tables.len(),
        result.missing_columns.len(),
        result.missing_indexes.len(),
        result.missing_constraints.len(),
        result.nullable_core_columns.len(),
        result.applied_migration_count,
        result.missing_migrations.len()
    ));

    if !result.missing_tables.is_empty() {
        report.push_str("## Missing Tables\n");
        for table in &result.missing_tables {
            report.push_str(&format!("- {table}\n"));
        }
        report.push('\n');
    }

    if !result.missing_columns.is_empty() {
        report.push_str("## Missing Columns\n");
        for col in &result.missing_columns {
            report.push_str(&format!("- {col}\n"));
        }
        report.push('\n');
    }

    if !result.missing_indexes.is_empty() {
        report.push_str("## Missing Indexes\n");
        for idx in &result.missing_indexes {
            report.push_str(&format!("- {idx}\n"));
        }
        report.push('\n');
    }

    if !result.missing_constraints.is_empty() {
        report.push_str("## Missing Constraints\n");
        for constraint in &result.missing_constraints {
            report.push_str(&format!("- {constraint}\n"));
        }
        report.push('\n');
    }

    if !result.nullable_core_columns.is_empty() {
        report.push_str("## Nullable Core Columns\n");
        for column in &result.nullable_core_columns {
            report.push_str(&format!("- {column}\n"));
        }
        report.push('\n');
    }

    if !result.missing_migrations.is_empty() {
        report.push_str("## Missing Migrations\n");
        for v in &result.missing_migrations {
            report.push_str(&format!("- {v}\n"));
        }
        report.push('\n');
    }

    if !result.warnings.is_empty() {
        report.push_str("## Warnings\n");
        for warn in &result.warnings {
            report.push_str(&format!("- {warn}\n"));
        }
        report.push('\n');
    }

    report
}

/// 真 baseline 上的健康检查往返（C44-0 补覆盖）见 `db_tests.rs`；
/// 模块路径保持 `schema_health_check::tests` / `schema_health_check::db_tests`。
#[cfg(test)]
mod tests;

/// 真 baseline 上的健康检查往返（C44-0 补覆盖）。
///
/// 此前这些检查 SQL（`check_missing_tables` / `check_missing_columns` /
/// `check_missing_indexes` / `check_field_naming_issues`）**只有** CI 的
/// `schema_health_check` 二进制在跑，`cargo nextest` 侧一条都没有：模块里 12 条用例
/// 全是纯函数（结构、计数、索引清单去重），SQL 一次也不执行。R8 要的"该模块的真
/// baseline 往返"因此缺失，C44 的转换也就没有运行期证据。
///
/// STO-09 追加了 `check_missing_constraints` / `check_nullable_core_columns` 两条，
/// 这里断言的是**所有 missing/可空集合为空**（= 全部检查 SQL 的真实行为）。刻意**不**
/// 断言 `passed`：隔离 schema 是把 v12 基线直接 apply 出来的裸 schema，没有
/// `_sqlx_migrations` 记账，`check_migration_completeness` 会如实报告"缺迁移"并把
/// `passed` 置 false —— 那与本次要覆盖的表/列/索引/约束检查是两件事。
#[cfg(test)]
mod db_tests;
