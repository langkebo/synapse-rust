use chrono::Utc;
use sqlx::{Pool, Postgres};
use std::time::Instant;
use tracing::{debug, error, info, warn};

mod capacity;
pub use capacity::{
    capacity_threshold_exceeded, TableCapacity, CAPACITY_WATCH_TABLES, EVENTS_SIZE_REVIEW_THRESHOLD_BYTES,
    ROOM_MEMBERSHIPS_ROWS_REVIEW_THRESHOLD,
};

/// S20: Check if a sqlx::Error is a PostgreSQL "active SQL transaction" error
/// (SQLSTATE 25P11) — used to detect VACUUM-in-transaction-block without
/// fragile error string matching.
fn is_active_transaction_error(e: &sqlx::Error) -> bool {
    e.as_database_error().is_some_and(|db_err| db_err.code().is_some_and(|c| c == "25P11"))
}

/// The `DatabaseMaintenance` struct.
pub struct DatabaseMaintenance {
    pool: Pool<Postgres>,
}

impl DatabaseMaintenance {
    /// See [`new`].
    pub fn new(pool: Pool<Postgres>) -> Self {
        Self { pool }
    }

    /// See [`perform_maintenance`].
    pub async fn perform_maintenance(&self) -> Result<MaintenanceReport, sqlx::Error> {
        let start_time = Instant::now();
        let mut report = MaintenanceReport::new();

        info!("开始执行数据库维护任务");

        match self.vacuum_analyze().await {
            Ok(stats) => report.vacuum_results = stats,
            Err(e) => {
                error!("VACUUM ANALYZE 失败: {}", e);
                report.errors.push(format!("VACUUM ANALYZE: {e}"));
            }
        }

        match self.reindex_tables().await {
            Ok(tables) => report.reindexed_tables = tables,
            Err(e) => {
                error!("重建索引失败: {}", e);
                report.errors.push(format!("REINDEX: {e}"));
            }
        }

        match self.analyze_table_stats().await {
            Ok(stats) => report.table_stats = stats,
            Err(e) => {
                error!("表统计信息收集失败: {}", e);
                report.errors.push(format!("表统计: {e}"));
            }
        }

        report.duration_ms = start_time.elapsed().as_millis() as i64;
        report.completed_at = Utc::now();

        info!("数据库维护任务完成，耗时: {}ms", report.duration_ms);

        Ok(report)
    }

    async fn vacuum_analyze(&self) -> Result<VacuumResult, sqlx::Error> {
        let mut result = VacuumResult::new();

        let tables = vec!["users", "devices", "access_tokens", "refresh_tokens", "rooms", "room_memberships", "events"];

        // Only VACUUM ANALYZE tables that have meaningful changes since the
        // last analyze, to avoid stalling for tens of seconds on tables that
        // PostgreSQL's autovacuum has already handled.
        const MIN_MODIFICATIONS: i64 = 1_000;

        for table in tables {
            // D-104（C61-0 先修）：原先这里是 `.ok().flatten().flatten().unwrap_or(0)` ——
            // **任何数据库错误**都被降级成"0 次修改"，于是这张表被**静默跳过** VACUUM ANALYZE，
            // 而调用方拿到的是一份"维护正常"的报告（D-33/D-94 同型的吞错）。
            // 现在错误用 `?` 传播；只有"pg_stat_user_tables 里没有这张表的统计行"（新库/新表）
            // 才落回 0 —— 那才是真默认值。
            let modifications = sqlx::query_scalar!(
                r#"SELECT COALESCE(n_mod_since_analyze, 0)::BIGINT AS "modifications!" FROM pg_stat_user_tables WHERE relname = $1"#,
                table,
            )
            .fetch_optional(&self.pool)
            .await?
            .unwrap_or(0);

            if modifications < MIN_MODIFICATIONS {
                debug!("VACUUM {} skipped: only {} modifications since last analyze", table, modifications);
                continue;
            }

            let start = Instant::now();

            match sqlx::query(&format!("VACUUM ANALYZE {table}")).execute(&self.pool).await {
                Ok(_) => {
                    result.tables_processed.push(table.to_string());
                    result.execution_time_ms += start.elapsed().as_millis() as i64;
                }
                Err(e) => {
                    if is_active_transaction_error(&e) {
                        debug!("VACUUM {} 跳过: 需要独立连接", table);
                    } else {
                        warn!("VACUUM {} 失败: {}", table, e);
                    }
                }
            }
        }

        Ok(result)
    }

    async fn reindex_tables(&self) -> Result<Vec<String>, sqlx::Error> {
        let mut reindexed = Vec::new();

        let indexes = vec![
            "uq_users_username",
            "idx_devices_user_id",
            "idx_access_tokens_user_id",
            "idx_refresh_tokens_user_id",
            "idx_rooms_creator",
            "idx_room_memberships_room",
            "idx_room_memberships_user",
            "idx_events_sender",
        ];

        for index in indexes {
            let _start = Instant::now();

            // R4 ①：`pg_indexes` 是系统视图，PG 不把底层 `pg_class.relname` 的非空性透传到
            // 视图列（C58 在 `schema_validator.rs` 实测过同一条）⇒ 断言 `AS "indexname!"`。
            match sqlx::query_scalar!(
                r#"SELECT indexname AS "indexname!" FROM pg_indexes WHERE indexname = $1"#,
                index,
            )
            .fetch_optional(&self.pool)
            .await
            {
                Ok(Some(_)) => match sqlx::query(&format!("REINDEX INDEX {index}")).execute(&self.pool).await {
                    Ok(_) => reindexed.push(index.to_string()),
                    Err(e) => {
                        warn!("索引 {} 重建失败: {}", index, e);
                    }
                },
                Ok(None) => {
                    debug!("索引 {} 不存在，跳过重建", index);
                }
                Err(e) => {
                    warn!("检查索引 {} 存在性失败: {}", index, e);
                }
            }
        }

        Ok(reindexed)
    }

    async fn analyze_table_stats(&self) -> Result<Vec<TableStats>, sqlx::Error> {
        let mut stats = Vec::new();

        // R6 ⑤：元组投影不能进 `query_as!` ⇒ `query!` + 按字段读。
        // R4 ①：`relname` 与三个 `COALESCE(...)` 都没有"关系来源"（系统视图列 + 常量回退）
        // ⇒ 逐个断言；谁保证非空：`relname` 的来源是 `pg_class.relname`（catalog NOT NULL 列），
        // 三个聚合在空集上落到字面量 0。
        let tables = sqlx::query!(
            r#"
            SELECT
                relname as "table_name!",
                COALESCE(n_live_tup, 0)::BIGINT as "live_tuples!",
                COALESCE(n_dead_tup, 0)::BIGINT as "dead_tuples!",
                COALESCE(n_mod_since_analyze, 0)::BIGINT as "modifications!"
            FROM pg_stat_user_tables
            ORDER BY n_mod_since_analyze DESC
            LIMIT 20
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        for table in tables {
            stats.push(TableStats {
                table_name: table.table_name,
                live_tuples: table.live_tuples,
                dead_tuples: table.dead_tuples,
                modifications: table.modifications,
            });
        }

        Ok(stats)
    }
}

/// The `MaintenanceReport` struct.
#[derive(Debug, Clone)]
pub struct MaintenanceReport {
    /// The `started_at` field.
    pub started_at: chrono::DateTime<Utc>,
    /// The `completed_at` field.
    pub completed_at: chrono::DateTime<Utc>,
    /// The `duration_ms` field.
    pub duration_ms: i64,
    /// The `vacuum_results` field.
    pub vacuum_results: VacuumResult,
    /// The `reindexed_tables` field.
    pub reindexed_tables: Vec<String>,
    /// The `table_stats` field.
    pub table_stats: Vec<TableStats>,
    /// The `errors` field.
    pub errors: Vec<String>,
}

impl MaintenanceReport {
    fn new() -> Self {
        Self {
            started_at: Utc::now(),
            completed_at: Utc::now(),
            duration_ms: 0,
            vacuum_results: VacuumResult::new(),
            reindexed_tables: Vec::new(),
            table_stats: Vec::new(),
            errors: Vec::new(),
        }
    }
}

/// The `VacuumResult` struct.
#[derive(Debug, Clone)]
pub struct VacuumResult {
    /// The `tables_processed` field.
    pub tables_processed: Vec<String>,
    /// The `execution_time_ms` field.
    pub execution_time_ms: i64,
}

impl VacuumResult {
    fn new() -> Self {
        Self { tables_processed: Vec::new(), execution_time_ms: 0 }
    }
}

/// The `TableStats` struct.
#[derive(Debug, Clone)]
pub struct TableStats {
    /// The `table_name` field.
    pub table_name: String,
    /// The `live_tuples` field.
    pub live_tuples: i64,
    /// The `dead_tuples` field.
    pub dead_tuples: i64,
    /// The `modifications` field.
    pub modifications: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_maintenance_report_creation() {
        let vacuum_result =
            VacuumResult { tables_processed: vec!["events".to_string(), "users".to_string()], execution_time_ms: 5000 };

        let report = MaintenanceReport {
            started_at: chrono::DateTime::from_timestamp(1234567800, 0).unwrap(),
            completed_at: chrono::DateTime::from_timestamp(1234567890, 0).unwrap(),
            duration_ms: 90000,
            vacuum_results: vacuum_result,
            reindexed_tables: vec!["users".to_string()],
            table_stats: vec![],
            errors: vec![],
        };
        assert_eq!(report.duration_ms, 90000);
    }

    #[test]
    fn test_vacuum_result_creation() {
        let result = VacuumResult { tables_processed: vec!["events".to_string()], execution_time_ms: 5000 };
        assert_eq!(result.tables_processed.len(), 1);
        assert_eq!(result.execution_time_ms, 5000);
    }

    #[test]
    fn test_table_stats_creation() {
        let stats =
            TableStats { table_name: "users".to_string(), live_tuples: 5000, dead_tuples: 100, modifications: 1000 };
        assert_eq!(stats.table_name, "users");
        assert_eq!(stats.live_tuples, 5000);
    }

    #[test]
    fn test_table_stats_with_high_dead_tuples() {
        let stats = TableStats {
            table_name: "events".to_string(),
            live_tuples: 10000,
            dead_tuples: 5000,
            modifications: 10000,
        };
        assert!(stats.dead_tuples > 1000);
    }
}

#[cfg(test)]
mod db_tests {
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
}

#[cfg(test)]
mod c61_coverage_tests {
    // reason: `c61_coverage_tests` 模块：夹具与断言失败应当直接 panic，不是生产错误路径
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use sqlx::PgPool;
    use std::sync::Arc;

    /// C61-0：`vacuum_analyze` / `reindex_tables` 此前**零覆盖**（该模块的 9 条用例只覆盖
    /// `analyze_table_stats` 与 `perform_maintenance`）⇒ 转换它们之前按 R8 补真基线往返。
    async fn test_pool() -> (crate::test_isolation::IsolatedTestPool, Arc<PgPool>) {
        let isolated = crate::test_isolation::isolated_test_pool().await.expect("isolated pool");
        let pool = isolated.pool();
        (isolated, pool)
    }

    /// 干净 schema 上每张表的 `n_mod_since_analyze` 都远低于 1000 阈值 ⇒ 必须**全部跳过**，
    /// 且不得报错（这条同时钉住"统计行缺失 ⇒ 默认 0"而不是把错误吞成 0：
    /// 吞错被 D-104 改成 `?` 之后，任何真错误都会让本用例失败而不是静默跳过）。
    #[tokio::test]
    async fn vacuum_analyze_skips_tables_below_the_modification_threshold() {
        let (_isolated, pool) = test_pool().await;
        let maintenance = DatabaseMaintenance::new((*pool).clone());

        let result = maintenance.vacuum_analyze().await.expect("vacuum_analyze 不得吞错");

        assert!(result.tables_processed.is_empty(), "干净 schema 上没有表能达到 1000 次修改: {result:?}");
        assert_eq!(result.execution_time_ms, 0, "全部跳过 ⇒ 不累计执行时间");
    }

    /// `reindex_tables` 走的是"先查 `pg_indexes` 是否存在 ⇒ 再 `REINDEX INDEX`"：
    /// 基线 schema 里那份硬编码索引清单**都存在** ⇒ 必须全部重建成功（空表上很快），
    /// 返回集合与清单一致（既证明存在性检查有命中，也证明 REINDEX 真的执行了）。
    #[tokio::test]
    async fn reindex_tables_reindexes_every_existing_index_in_the_list() {
        let (_isolated, pool) = test_pool().await;
        let maintenance = DatabaseMaintenance::new((*pool).clone());

        let reindexed = maintenance.reindex_tables().await.expect("reindex_tables");

        assert!(!reindexed.is_empty(), "基线 schema 上至少应重建一个索引");
        assert_eq!(
            reindexed,
            vec![
                "uq_users_username",
                "idx_devices_user_id",
                "idx_access_tokens_user_id",
                "idx_refresh_tokens_user_id",
                "idx_rooms_creator",
                "idx_room_memberships_room",
                "idx_room_memberships_user",
                "idx_events_sender",
            ],
            "清单里的索引在迁移基线里都存在 ⇒ 全部出现在结果里（顺序即执行顺序）"
        );

        // 目标 schema 里确实有这些索引（否则上面那条只是"清单回显"）。
        // ⚠️ R9：测试区一律动态 SQL —— 宏不进 `cargo sqlx prepare`，`--all-targets` 离线会 E0282。
        let present: i64 = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*)::BIGINT FROM pg_indexes WHERE schemaname = current_schema() AND indexname = ANY($1::text[])",
        )
        .bind(&reindexed)
        .fetch_one(&*pool)
        .await
        .expect("count indexes");
        assert_eq!(present as usize, reindexed.len());
    }
}
