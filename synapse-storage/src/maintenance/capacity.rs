//! STO-34b 容量门禁：重点表的容量快照与评审阈值。
//!
//! 阶段 1（`room_memberships` 改为 HASH(room_id) 分区）已落地；阶段 2
//! （`events` 分区）只在容量指标越线后才进入评审，因此这里只负责采集与判定，
//! 不做任何 DDL。

use sqlx::Row;

use super::DatabaseMaintenance;

/// STO-34b 容量门禁关注的两张表：`events` 与 `room_memberships`。
///
/// 设计依据见审计设计文档 §8.7：阶段 1（`room_memberships` 分区）已落地，
/// 阶段 2（`events` 分区）只有在容量指标越线后才进入评审。
pub const CAPACITY_WATCH_TABLES: [&str; 2] = ["events", "room_memberships"];

/// `events` 总字节数达到该值（50 GiB）即触发阶段 2（`events` 分区）评审。
pub const EVENTS_SIZE_REVIEW_THRESHOLD_BYTES: i64 = 50 * 1024 * 1024 * 1024;

/// `room_memberships` 活跃行数达到该值（500 万）即触发阶段 1 收益复核。
pub const ROOM_MEMBERSHIPS_ROWS_REVIEW_THRESHOLD: i64 = 5_000_000;

/// 单张重点表的容量快照（分区表按子分区聚合）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableCapacity {
    /// 表名（分区表为父表名）。
    pub table_name: String,
    /// 含索引与 TOAST 的总字节数。
    pub total_bytes: i64,
    /// 活跃元组估算（`pg_stat_user_tables.n_live_tup`，分区表求和）。
    pub live_tuples: i64,
    /// 死元组估算（分区表求和）。
    pub dead_tuples: i64,
    /// autovacuum 累计次数（分区表求和）。
    pub autovacuum_count: i64,
}

/// 判断容量快照是否越过 STO-34b 的评审阈值。
///
/// 阈值只针对 [`CAPACITY_WATCH_TABLES`] 中的表；其他表永远返回 `false`。
pub fn capacity_threshold_exceeded(capacity: &TableCapacity) -> bool {
    match capacity.table_name.as_str() {
        "events" => capacity.total_bytes >= EVENTS_SIZE_REVIEW_THRESHOLD_BYTES,
        "room_memberships" => capacity.live_tuples >= ROOM_MEMBERSHIPS_ROWS_REVIEW_THRESHOLD,
        _ => false,
    }
}

impl DatabaseMaintenance {
    /// 采集 STO-34b 容量门禁指标（[`CAPACITY_WATCH_TABLES`]）。
    ///
    /// 分区父表本身没有物理存储，因此大小/行数/死元组/autovacuum 次数都按
    /// `pg_inherits` 把子分区聚合进来；非分区表则只统计自身。使用运行时查询
    /// （而非 `sqlx::query!`）以免为一条运维指标引入 SQL 离线元数据。
    pub async fn capacity_watchlist(&self) -> Result<Vec<TableCapacity>, sqlx::Error> {
        let watch_tables: Vec<String> = CAPACITY_WATCH_TABLES.iter().map(|table| (*table).to_string()).collect();
        let rows = sqlx::query(
            r#"
            SELECT
                c.relname AS table_name,
                COALESCE((
                    SELECT SUM(pg_total_relation_size(r.oid))
                    FROM pg_class r
                    WHERE r.oid = c.oid
                       OR r.oid IN (SELECT i.inhrelid FROM pg_inherits i WHERE i.inhparent = c.oid)
                ), 0)::BIGINT AS total_bytes,
                COALESCE((
                    SELECT SUM(COALESCE(st.n_live_tup, 0))
                    FROM pg_class r
                    LEFT JOIN pg_stat_user_tables st ON st.relid = r.oid
                    WHERE r.oid = c.oid
                       OR r.oid IN (SELECT i.inhrelid FROM pg_inherits i WHERE i.inhparent = c.oid)
                ), 0)::BIGINT AS live_tuples,
                COALESCE((
                    SELECT SUM(COALESCE(st.n_dead_tup, 0))
                    FROM pg_class r
                    LEFT JOIN pg_stat_user_tables st ON st.relid = r.oid
                    WHERE r.oid = c.oid
                       OR r.oid IN (SELECT i.inhrelid FROM pg_inherits i WHERE i.inhparent = c.oid)
                ), 0)::BIGINT AS dead_tuples,
                COALESCE((
                    SELECT SUM(COALESCE(st.autovacuum_count, 0))
                    FROM pg_class r
                    LEFT JOIN pg_stat_user_tables st ON st.relid = r.oid
                    WHERE r.oid = c.oid
                       OR r.oid IN (SELECT i.inhrelid FROM pg_inherits i WHERE i.inhparent = c.oid)
                ), 0)::BIGINT AS autovacuum_count
            FROM pg_class c
            JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE c.relname = ANY($1) AND n.nspname = current_schema()
            ORDER BY c.relname
            "#,
        )
        .bind(watch_tables)
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Ok(TableCapacity {
                    table_name: row.try_get("table_name")?,
                    total_bytes: row.try_get("total_bytes")?,
                    live_tuples: row.try_get("live_tuples")?,
                    dead_tuples: row.try_get("dead_tuples")?,
                    autovacuum_count: row.try_get("autovacuum_count")?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capacity(table_name: &str, total_bytes: i64, live_tuples: i64) -> TableCapacity {
        TableCapacity {
            table_name: table_name.to_string(),
            total_bytes,
            live_tuples,
            dead_tuples: 0,
            autovacuum_count: 0,
        }
    }

    #[test]
    fn test_capacity_threshold_exceeded_events_is_size_based() {
        assert!(!capacity_threshold_exceeded(&capacity("events", EVENTS_SIZE_REVIEW_THRESHOLD_BYTES - 1, 0)));
        assert!(capacity_threshold_exceeded(&capacity("events", EVENTS_SIZE_REVIEW_THRESHOLD_BYTES, 0)));
    }

    #[test]
    fn test_capacity_threshold_exceeded_room_memberships_is_row_based() {
        assert!(!capacity_threshold_exceeded(&capacity(
            "room_memberships",
            0,
            ROOM_MEMBERSHIPS_ROWS_REVIEW_THRESHOLD - 1
        )));
        assert!(capacity_threshold_exceeded(&capacity("room_memberships", 0, ROOM_MEMBERSHIPS_ROWS_REVIEW_THRESHOLD)));
    }

    #[test]
    fn test_capacity_threshold_ignores_unwatched_tables() {
        assert!(!capacity_threshold_exceeded(&capacity("users", i64::MAX, i64::MAX)));
    }
}
