//! DB-backed tests for [`super::DatabaseMaintenance`].
//!
//! Split out of `maintenance.rs` to keep that file under the 600-line cap
//! (`file_size_ratchet`); the module path and `super::*` scope are unchanged.

use super::*;
use serial_test::serial;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Shared `public` is deliberately replaced by a per-test schema here:
/// these tests run schema-wide DDL (`VACUUM ANALYZE`, `REINDEX`) and read
/// `pg_stat_user_tables`; on shared `public` a sibling test's concurrent writes made
/// the statistics asserted here non-deterministic.
///
/// Eliminating the shared state removes the race instead of serialising around it
/// (AGENTS.md rule 7). The guard is returned with the pool so the schema outlives
/// the whole test — dropping it early spawns a background `DROP SCHEMA`.
async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<PgPool>) {
    let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
    let pool = isolated.pool();
    (isolated, pool)
}

/// NOTE: No cleanup function is needed here. `DatabaseMaintenance` only
/// queries PostgreSQL system catalogs (`pg_stat_user_tables`, `pg_indexes`)
/// and runs admin DDL commands (VACUUM ANALYZE, REINDEX). It writes to
/// zero application tables, so there is no test data to remove.

// --- analyze_table_stats (via perform_maintenance) ---

#[tokio::test]
async fn test_maintenance_analyze_table_stats_populates_data() {
    let (_isolated, pool) = test_pool().await;
    let maintenance = DatabaseMaintenance::new((*pool).clone());

    // analyze_table_stats is private; exercise it via perform_maintenance.
    // It queries pg_stat_user_tables which always has entries for any live database.
    let report = maintenance.perform_maintenance().await.expect("perform_maintenance should return Ok");

    // pg_stat_user_tables should have at least some rows for a live database.
    assert!(!report.table_stats.is_empty(), "table_stats should be non-empty for any live PostgreSQL database");

    // Each TableStats entry should have a non-empty table name.
    for stat in &report.table_stats {
        assert!(!stat.table_name.is_empty(), "table_name should not be empty");
    }
}

#[tokio::test]
async fn test_maintenance_analyze_table_stats_stays_within_limit() {
    let (_isolated, pool) = test_pool().await;
    let maintenance = DatabaseMaintenance::new((*pool).clone());

    // The internal query uses LIMIT 20, so table_stats should never exceed that.
    let report = maintenance.perform_maintenance().await.expect("perform_maintenance should return Ok");

    assert!(report.table_stats.len() <= 20, "analyze_table_stats LIMIT 20 should cap results");
}

/// STO-34b：`pg_stat_user_tables` 给每个分区叶子各记一行、父表三列恒为 0。
/// 统计必须按父表聚合整棵分区树，叶子分区名不能出现在结果里。
///
/// 隔离 schema 的模板克隆用 `CREATE TABLE ... (LIKE ...)`，**不保留分区关系**，
/// 所以基线里的 `room_memberships_pN` 在测试 schema 中是普通表，不能拿它当探针。
/// 这里自建一棵 HASH 分区探针表：插入行但不再 ANALYZE，让 `n_mod_since_analyze > 0`
/// （否则三列全 0 的探针表可能被 `LIMIT 20` + `ORDER BY modifications DESC` 挤出结果）。
/// 聚合失效时的红：`sto34b_probe_p0/p1` 各自成行、`sto34b_probe` 行缺失或 live=0。
#[tokio::test]
async fn test_maintenance_analyze_table_stats_aggregates_partitions_by_parent() {
    let (_isolated, pool) = test_pool().await;

    for stmt in [
        "CREATE TABLE sto34b_probe (id BIGINT NOT NULL, bucket INT NOT NULL) PARTITION BY HASH (bucket)",
        "CREATE TABLE sto34b_probe_p0 PARTITION OF sto34b_probe FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
        "CREATE TABLE sto34b_probe_p1 PARTITION OF sto34b_probe FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
        "INSERT INTO sto34b_probe SELECT g, (g % 2)::INT FROM generate_series(1, 10) g",
        // backend-local 的统计计数默认延迟合并；强制刷新，避免探针表在
        // `pg_stat_user_tables` 里仍显示 0 修改数而被 ORDER BY + LIMIT 20 挤掉。
        "SELECT pg_stat_force_next_flush()",
    ] {
        sqlx::query(stmt).execute(&*pool).await.expect("partition probe fixture statement");
    }

    let maintenance = DatabaseMaintenance::new((*pool).clone());
    let report = maintenance.perform_maintenance().await.expect("perform_maintenance should return Ok");

    let names: Vec<&str> = report.table_stats.iter().map(|stat| stat.table_name.as_str()).collect();

    let parent = report
        .table_stats
        .iter()
        .find(|stat| stat.table_name == "sto34b_probe")
        .unwrap_or_else(|| panic!("partitioned parent must appear as one aggregated row, got {names:?}"));
    assert_eq!(parent.live_tuples, 10, "parent row must sum both leaf partitions, got {parent:?}");

    let leaked: Vec<&str> =
        names.iter().copied().filter(|name| *name == "sto34b_probe_p0" || *name == "sto34b_probe_p1").collect();
    assert!(leaked.is_empty(), "leaf partitions must be aggregated into the parent, got {leaked:?}");
}

#[tokio::test]
async fn test_capacity_watchlist_aggregates_partitioned_table_sizes() {
    let (_isolated, pool) = test_pool().await;
    let maintenance = DatabaseMaintenance::new((*pool).clone());

    let capacities = maintenance.capacity_watchlist().await.expect("capacity_watchlist should return Ok");
    let names: Vec<&str> = capacities.iter().map(|capacity| capacity.table_name.as_str()).collect();
    assert!(names.contains(&"events"), "watchlist must include events, got {names:?}");
    assert!(names.contains(&"room_memberships"), "watchlist must include room_memberships, got {names:?}");

    let events = capacities.iter().find(|capacity| capacity.table_name == "events").expect("events row");
    assert!(events.total_bytes > 0, "events should occupy storage");

    let memberships =
        capacities.iter().find(|capacity| capacity.table_name == "room_memberships").expect("room_memberships row");
    // STO-34b 阶段 1：分区父表自身没有物理存储，聚合值 > 0 证明 16 个子分区被计入。
    assert!(memberships.total_bytes > 0, "partitioned room_memberships must report aggregated partition size");
}

// --- perform_maintenance integration ---
#[tokio::test]
async fn test_perform_maintenance_returns_valid_report() {
    let (_isolated, pool) = test_pool().await;
    let maintenance = DatabaseMaintenance::new((*pool).clone());

    let report = maintenance.perform_maintenance().await.expect("perform_maintenance should return Ok");

    // The report must have a non-negative duration.
    assert!(report.duration_ms >= 0, "duration_ms should be non-negative");

    // completed_at should be set after started_at (or equal within the same
    // instant for a trivial run).
    assert!(report.completed_at >= report.started_at, "completed_at should not precede started_at");

    // reindexed_tables may be empty (REINDEX blocked in tx) but it must
    // always be present as a Vec.
    // (type system already enforces this; assertion for documentation.)
}

#[tokio::test]
async fn test_perform_maintenance_errors_field_is_present() {
    let (_isolated, pool) = test_pool().await;
    let maintenance = DatabaseMaintenance::new((*pool).clone());

    let report = maintenance.perform_maintenance().await.expect("perform_maintenance should return Ok");

    // errors is always present even when empty.
    // VACUUM/REINDEX may log transaction-block errors, but they are caught
    // and the report is still returned as Ok.
    // The errors Vec must exist (type system enforces this). Assert it can
    // be iterated.
    let error_count = report.errors.len();
    // Log the error count for visibility; no hard assertion because it
    // depends on whether VACUUM/REINDEX succeed in the test environment.
    eprintln!("Maintenance report error count: {error_count}");
}

#[tokio::test]
async fn test_perform_maintenance_vacuum_result_is_present() {
    let (_isolated, pool) = test_pool().await;
    let maintenance = DatabaseMaintenance::new((*pool).clone());

    let report = maintenance.perform_maintenance().await.expect("perform_maintenance should return Ok");

    // vacuum_results always present — tables_processed may be 0 when
    // VACUUM is blocked inside a transaction, but the VacuumResult struct
    // is always populated.
    assert!(report.vacuum_results.execution_time_ms >= 0);
}

// --- Idempotency / repeated calls ---

#[tokio::test]
#[serial]
async fn test_perform_maintenance_idempotent_twice() {
    let (_isolated, pool) = test_pool().await;
    let maintenance = DatabaseMaintenance::new((*pool).clone());

    let report1 = maintenance.perform_maintenance().await.expect("first perform_maintenance should succeed");

    let report2 = maintenance.perform_maintenance().await.expect("second perform_maintenance should succeed");

    // Both reports should have non-empty table_stats (pg_stat_user_tables
    // is stable across calls from the same connection).
    assert!(!report1.table_stats.is_empty(), "first report should have table stats");
    assert!(!report2.table_stats.is_empty(), "second report should have table stats");

    // Verify vacuum results are populated in both calls.
    assert!(report1.vacuum_results.execution_time_ms >= 0);
    assert!(report2.vacuum_results.execution_time_ms >= 0);

    // The vacuum results should be consistent across repeated calls
    // (execution time may vary slightly, but should both be populated).
    // Note: table_stats names may differ between runs due to parallel tests
    // modifying the schema, so we don't compare them.
}

// --- MaintenanceReport struct validation ---

#[tokio::test]
async fn test_maintenance_report_timestamps_are_recent() {
    let before = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;

    let (_isolated, pool) = test_pool().await;
    let maintenance = DatabaseMaintenance::new((*pool).clone());

    let report = maintenance.perform_maintenance().await.expect("perform_maintenance should return Ok");

    let after = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 + 5; // small buffer

    // Both timestamps should be within [before, after] of the current wall clock.
    let started_ts = report.started_at.timestamp();
    let completed_ts = report.completed_at.timestamp();

    assert!(
        started_ts >= before && started_ts <= after,
        "started_at {started_ts} should be between {before} and {after}"
    );
    assert!(
        completed_ts >= before && completed_ts <= after,
        "completed_at {completed_ts} should be between {before} and {after}"
    );
}

// --- Constructor smoke test ---

#[tokio::test]
async fn test_database_maintenance_new_creates_instance() {
    let (_isolated, pool) = test_pool().await;
    let maintenance = DatabaseMaintenance::new((*pool).clone());

    // Construction succeeded. Now call a method to prove the pool is usable.
    let report =
        maintenance.perform_maintenance().await.expect("perform_maintenance after construction should succeed");

    assert!(report.duration_ms >= 0);
}
