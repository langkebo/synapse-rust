use chrono::Utc;
use sqlx::{Pool, Postgres, Row};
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
            // 现在错误用 `?` 传播；只有"pg_class 里没有这张表"（新库/新表）才落回 0 —— 那才是真默认值。
            //
            // STO-34b：`room_memberships` 已是声明式 HASH 分区（父表 `relkind = 'p'`）。
            // 父表在 `pg_stat_user_tables` 里的 `n_mod_since_analyze` 恒为 0（统计不会聚合到
            // 子分区），只查父表就会永远跳过它的 VACUUM ANALYZE。这里按 `pg_inherits` 把父表与
            // 直接子分区的修改数求和。用运行时查询（而非 `sqlx::query!`）是为了不为一条运维
            // 指标引入离线元数据，与 `maintenance/capacity.rs` 的聚合口径一致。
            let row = sqlx::query(
                r#"
                SELECT COALESCE((
                    SELECT SUM(COALESCE(st.n_mod_since_analyze, 0))
                    FROM pg_class r
                    LEFT JOIN pg_stat_user_tables st ON st.relid = r.oid
                    WHERE r.oid = c.oid
                       OR r.oid IN (SELECT i.inhrelid FROM pg_inherits i WHERE i.inhparent = c.oid)
                ), 0)::BIGINT AS modifications
                FROM pg_class c
                JOIN pg_namespace n ON n.oid = c.relnamespace
                WHERE c.relname = $1
                  AND c.relkind IN ('r', 'p')
                  AND n.nspname = current_schema()
                "#,
            )
            .bind(table)
            .fetch_optional(&self.pool)
            .await?;

            let modifications = match row {
                Some(row) => row.try_get::<i64, _>("modifications")?,
                None => 0,
            };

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

        // STO-34b：`room_memberships` 是声明式 HASH 分区（父表 + 16 个子分区）。
        // `pg_stat_user_tables` 里父表三列恒为 0、子分区各占一行，直接按行读取会同时
        // **低报父表**并让 16 个 `_pN` 行挤占 `LIMIT 20`。这里用递归 CTE 以"根表"为
        // 单位聚合整棵分区树（未分区的普通表即它自己），统计口径与 `VACUUM ANALYZE`
        // 的目标表一致。运行时查询（非 `sqlx::query!`）同 `maintenance/capacity.rs`：
        // 不为一组运维指标引入离线元数据。
        let rows = sqlx::query(
            r#"
            WITH RECURSIVE roots AS (
                SELECT c.oid, c.relname
                FROM pg_class c
                JOIN pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname = current_schema()
                  AND c.relkind IN ('r', 'p')
                  AND NOT EXISTS (SELECT 1 FROM pg_inherits i WHERE i.inhrelid = c.oid)
            ),
            tree AS (
                SELECT r.oid AS root_oid, r.relname AS root_name, r.oid AS relid
                FROM roots r
                UNION ALL
                SELECT t.root_oid, t.root_name, i.inhrelid
                FROM tree t
                JOIN pg_inherits i ON i.inhparent = t.relid
            )
            SELECT
                t.root_name AS table_name,
                COALESCE(SUM(COALESCE(st.n_live_tup, 0)), 0)::BIGINT AS live_tuples,
                COALESCE(SUM(COALESCE(st.n_dead_tup, 0)), 0)::BIGINT AS dead_tuples,
                COALESCE(SUM(COALESCE(st.n_mod_since_analyze, 0)), 0)::BIGINT AS modifications
            FROM tree t
            LEFT JOIN pg_stat_user_tables st ON st.relid = t.relid
            GROUP BY t.root_oid, t.root_name
            ORDER BY modifications DESC
            LIMIT 20
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        stats.reserve(rows.len());
        for row in rows {
            stats.push(TableStats {
                table_name: row.try_get("table_name")?,
                live_tuples: row.try_get("live_tuples")?,
                dead_tuples: row.try_get("dead_tuples")?,
                modifications: row.try_get("modifications")?,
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
mod db_tests;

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
