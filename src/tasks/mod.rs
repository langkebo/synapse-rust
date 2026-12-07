use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tokio::time;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use synapse_storage::maintenance::{capacity_threshold_exceeded, DatabaseMaintenance, MaintenanceReport};
use synapse_storage::monitoring::{DataIntegrityReport, DatabaseHealthStatus, PerformanceMetrics};
use synapse_storage::Database;

/// Startup grace period: time to let connections warm up before the first
/// heavy metric collection run (performance / integrity / maintenance).
const STARTUP_GRACE_PERIOD: Duration = Duration::from_secs(60);

/// Maintenance tasks get a longer grace period — VACUUM ANALYZE on cold tables
/// can stall for tens of seconds, so we give it 5 minutes.
const MAINTENANCE_STARTUP_DELAY: Duration = Duration::from_secs(300);

/// Default health check interval (seconds) when not configured.
const DEFAULT_HEALTH_CHECK_INTERVAL_SECS: u64 = 10;

/// Default pool metrics update interval (seconds) when not configured.
const DEFAULT_POOL_METRICS_UPDATE_INTERVAL_SECS: u64 = 5;

/// Default performance check interval (seconds) when not configured.
const DEFAULT_PERFORMANCE_CHECK_INTERVAL_SECS: u64 = 300;

/// Default integrity check interval (seconds) when not configured.
const DEFAULT_INTEGRITY_CHECK_INTERVAL_SECS: u64 = 3600;

/// Default maintenance interval (seconds) when not configured.
const DEFAULT_MAINTENANCE_INTERVAL_SECS: u64 = 86400;

/// The `ScheduledTasks` struct.
pub struct ScheduledTasks {
    /// The database instance for periodic tasks.
    pub database: Arc<Database>,
    /// Optional reference to ServerMetrics for publishing pool stats.
    /// Set by server wiring; if None, pool metrics are not published.
    pub server_metrics: Option<Arc<synapse_common::server_metrics::ServerMetrics>>,
    last_health_status: Arc<RwLock<Option<DatabaseHealthStatus>>>,
    last_performance_metrics: Arc<RwLock<Option<PerformanceMetrics>>>,
    last_integrity_report: Arc<RwLock<Option<DataIntegrityReport>>>,
    last_maintenance_report: Arc<RwLock<Option<MaintenanceReport>>>,
    health_check_interval: Duration,
    pool_metrics_update_interval: Duration,
    performance_check_interval: Duration,
    integrity_check_interval: Duration,
    maintenance_interval: Duration,
}

impl ScheduledTasks {
    /// Construct [] using intervals from the global config, plus an optional
    /// ServerMetrics handle for publishing pool stats.
    pub fn from_config(
        database: Arc<Database>,
        server_config: &synapse_common::config::ServerConfig,
        server_metrics: Option<Arc<synapse_common::server_metrics::ServerMetrics>>,
    ) -> Self {
        let health = if server_config.health_check_interval_secs > 0 {
            Duration::from_secs(server_config.health_check_interval_secs)
        } else {
            Duration::from_secs(DEFAULT_HEALTH_CHECK_INTERVAL_SECS)
        };
        let pool_metrics = if server_config.pool_metrics_update_interval_secs > 0 {
            Duration::from_secs(server_config.pool_metrics_update_interval_secs)
        } else {
            Duration::from_secs(DEFAULT_POOL_METRICS_UPDATE_INTERVAL_SECS)
        };
        let performance = if server_config.performance_check_interval_secs > 0 {
            Duration::from_secs(server_config.performance_check_interval_secs)
        } else {
            Duration::from_secs(DEFAULT_PERFORMANCE_CHECK_INTERVAL_SECS)
        };
        let integrity = if server_config.integrity_check_interval_secs > 0 {
            Duration::from_secs(server_config.integrity_check_interval_secs)
        } else {
            Duration::from_secs(DEFAULT_INTEGRITY_CHECK_INTERVAL_SECS)
        };
        let maintenance = if server_config.maintenance_interval_secs > 0 {
            Duration::from_secs(server_config.maintenance_interval_secs)
        } else {
            Duration::from_secs(DEFAULT_MAINTENANCE_INTERVAL_SECS)
        };
        Self::from_parts(database, health, pool_metrics, performance, integrity, maintenance, server_metrics)
    }

    fn from_parts(
        database: Arc<Database>,
        health_check_interval: Duration,
        pool_metrics_update_interval: Duration,
        performance_check_interval: Duration,
        integrity_check_interval: Duration,
        maintenance_interval: Duration,
        server_metrics: Option<Arc<synapse_common::server_metrics::ServerMetrics>>,
    ) -> Self {
        Self {
            database,
            server_metrics,
            last_health_status: Arc::new(RwLock::new(None)),
            last_performance_metrics: Arc::new(RwLock::new(None)),
            last_integrity_report: Arc::new(RwLock::new(None)),
            last_maintenance_report: Arc::new(RwLock::new(None)),
            health_check_interval,
            pool_metrics_update_interval,
            performance_check_interval,
            integrity_check_interval,
            maintenance_interval,
        }
    }

    /// Spawn every background maintenance loop. Each loop terminates cleanly
    /// when `shutdown` is cancelled (SIGTERM → the server's `shutdown_token`
    /// is propagated here). Without this hook the four `tokio::spawn` tasks
    /// would continue running until the runtime is torn down — they would
    /// keep querying Postgres while the listener is closing, which surfaces
    /// as a noisy stream of "failed to perform database X" errors during
    /// graceful shutdown and delays process exit by the longest loop
    /// interval.
    pub fn start_all(&self, shutdown: CancellationToken) -> Vec<tokio::task::JoinHandle<()>> {
        vec![
            self.start_health_check_task(shutdown.clone()),
            self.start_pool_metrics_update_task(shutdown.clone()),
            self.start_performance_check_task(shutdown.clone()),
            self.start_integrity_check_task(shutdown.clone()),
            self.start_maintenance_task(shutdown),
        ]
    }

    fn start_health_check_task(&self, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
        let interval = self.health_check_interval;
        let database = self.database.clone();
        let last_status = self.last_health_status.clone();
        let server_metrics = self.server_metrics.clone();

        tokio::spawn(async move {
            let mut interval_timer = time::interval(interval);
            interval_timer.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    // Bias the select arm so a cancellation arriving exactly
                    // at tick time still breaks out instead of running one
                    // extra health check after SIGTERM.
                    biased;
                    _ = shutdown.cancelled() => {
                        info!("health check task exiting on shutdown");
                        break;
                    }
                    _ = interval_timer.tick() => {
                        match database.health_check().await {
                            Ok(status) => {
                                *last_status.write().await = Some(status.clone());

                                // Publish pool metrics to Prometheus if ServerMetrics is wired.
                                if let Some(ref metrics) = server_metrics {
                                    let pool = &status.connection_pool_status;
                                    let utilization = pool.connection_utilization / 100.0;
                                    metrics.update_pool_metrics(
                                        pool.busy_connections as f64,
                                        pool.idle_connections as f64,
                                        utilization,
                                        status.is_healthy,
                                    );
                                }

                                if !status.is_healthy {
                                    error!("Database health check failed: {:?}", status);
                                } else if status.connection_pool_status.connection_utilization > 85.0 {
                                    warn!(
                                        "High connection pool utilization: {:.1}%",
                                        status.connection_pool_status.connection_utilization
                                    );
                                }

                                info!(
                                    "Database health check completed: healthy={}, pool utilization={:.1}%",
                                    status.is_healthy, status.connection_pool_status.connection_utilization
                                );
                            }
                            Err(e) => {
                                error!("Failed to perform database health check: {}", e);
                            }
                        }
                    }
                }
            }
        })
    }

    fn start_pool_metrics_update_task(&self, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
        let interval = self.pool_metrics_update_interval;
        let database = self.database.clone();

        tokio::spawn(async move {
            let mut interval_timer = time::interval(interval);
            interval_timer.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {
                        info!("pool metrics update task exiting on shutdown");
                        break;
                    }
                    _ = interval_timer.tick() => {
                        database.update_pool_metrics().await;
                    }
                }
            }
        })
    }

    fn start_performance_check_task(&self, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
        let interval = self.performance_check_interval;
        let database = self.database.clone();
        let last_metrics = self.last_performance_metrics.clone();

        tokio::spawn(async move {
            // Avoid running heavy stat queries while the server is still
            // accepting its very first requests. Race the startup sleep
            // against shutdown so a SIGTERM during the 60 s grace window
            // does not block exit.
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {
                    info!("performance check task exiting during startup grace");
                    return;
                }
                _ = time::sleep(STARTUP_GRACE_PERIOD) => {}
            }

            let mut interval_timer = time::interval(interval);
            interval_timer.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {
                        info!("performance check task exiting on shutdown");
                        break;
                    }
                    _ = interval_timer.tick() => {
                        match database.get_performance_metrics().await {
                            Ok(metrics) => {
                                *last_metrics.write().await = Some(metrics.clone());

                                if metrics.slow_queries_count > 10 {
                                    warn!("High slow query count: {} queries", metrics.slow_queries_count);
                                }

                                if metrics.average_query_time_ms > 100.0 {
                                    warn!("High average query time: {:.2}ms", metrics.average_query_time_ms);
                                }

                                info!(
                                    "Performance metrics: avg_query={:.2}ms, slow_queries={}, tps={:.2}",
                                    metrics.average_query_time_ms, metrics.slow_queries_count, metrics.transactions_per_second
                                );
                            }
                            Err(e) => {
                                error!("Failed to collect performance metrics: {}", e);
                            }
                        }
                    }
                }
            }
        })
    }

    fn start_integrity_check_task(&self, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
        let interval = self.integrity_check_interval;
        let database = self.database.clone();
        let last_report = self.last_integrity_report.clone();

        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {
                    info!("integrity check task exiting during startup grace");
                    return;
                }
                _ = time::sleep(STARTUP_GRACE_PERIOD) => {}
            }

            let mut interval_timer = time::interval(interval);
            interval_timer.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {
                        info!("integrity check task exiting on shutdown");
                        break;
                    }
                    _ = interval_timer.tick() => {
                        match database.verify_data_integrity().await {
                            Ok(report) => {
                                *last_report.write().await = Some(report.clone());

                                // D-95：报告现在是"可违反的发现"列表（旧形态的四个向量里
                                // 两个结构上不可能命中、另两个没有生产者 ⇒ 恒 100 分）。
                                if report.overall_integrity_score < 80.0 {
                                    error!(
                                        "Data integrity issues detected: score={:.1}, findings={}",
                                        report.overall_integrity_score,
                                        report.findings.len()
                                    );
                                } else if report.overall_integrity_score < 90.0 {
                                    warn!("Data integrity score below optimal: {:.1}", report.overall_integrity_score);
                                }

                                info!(
                                    "Data integrity check: score={:.1}, findings={}",
                                    report.overall_integrity_score,
                                    report.findings.len()
                                );
                                for finding in &report.findings {
                                    warn!(
                                        kind = ?finding.kind,
                                        subject = %finding.subject,
                                        detail = %finding.detail,
                                        "data integrity finding"
                                    );
                                }
                            }
                            Err(e) => {
                                error!("Failed to verify data integrity: {}", e);
                            }
                        }
                    }
                }
            }
        })
    }

    fn start_maintenance_task(&self, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
        let interval = self.maintenance_interval;
        let pool = self.database.pool().clone();
        let last_report = self.last_maintenance_report.clone();
        let server_metrics = self.server_metrics.clone();

        tokio::spawn(async move {
            // VACUUM ANALYZE on cold tables can stall for tens of seconds.
            // Defer the first run to give startup traffic a smooth ramp;
            // PostgreSQL's autovacuum is sufficient for this window. The
            // startup sleep races against shutdown so a SIGTERM during the
            // 5 min grace window exits cleanly without firing VACUUM.
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {
                    info!("maintenance task exiting during startup delay");
                    return;
                }
                _ = time::sleep(MAINTENANCE_STARTUP_DELAY) => {}
            }

            let mut interval_timer = time::interval(interval);
            interval_timer.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {
                        info!("maintenance task exiting on shutdown");
                        break;
                    }
                    _ = interval_timer.tick() => {
                        info!("Starting scheduled database maintenance...");

                        let maintenance = DatabaseMaintenance::new(pool.clone());
                        match maintenance.perform_maintenance().await {
                            Ok(report) => {
                                *last_report.write().await = Some(report.clone());

                                if !report.errors.is_empty() {
                                    warn!("Maintenance completed with {} errors", report.errors.len());
                                } else {
                                    info!(
                                        "Database maintenance completed: duration={}ms, vacuum tables={}, reindexed={}",
                                        report.duration_ms,
                                        report.vacuum_results.tables_processed.len(),
                                        report.reindexed_tables.len()
                                    );
                                }

                                // STO-34b 容量观测：把 events / room_memberships 的
                                // 大小与行数写入 `synapse_db_table_capacity`，
                                // 越过阈值时显式告警，提示评估归档或进一步分区
                                // （阶段 2 `events` 分区已落地，告警不再触发分区实现评审）。
                                match maintenance.capacity_watchlist().await {
                                    Ok(capacities) => {
                                        for capacity in &capacities {
                                            if let Some(ref metrics) = server_metrics {
                                                metrics.db_table_capacity.set(
                                                    &[&capacity.table_name, "total_bytes"],
                                                    capacity.total_bytes as f64,
                                                );
                                                metrics.db_table_capacity.set(
                                                    &[&capacity.table_name, "live_tuples"],
                                                    capacity.live_tuples as f64,
                                                );
                                                metrics.db_table_capacity.set(
                                                    &[&capacity.table_name, "dead_tuples"],
                                                    capacity.dead_tuples as f64,
                                                );
                                                metrics.db_table_capacity.set(
                                                    &[&capacity.table_name, "autovacuum_count"],
                                                    capacity.autovacuum_count as f64,
                                                );
                                            }
                                            if capacity_threshold_exceeded(capacity) {
                                                warn!(
                                                    table = %capacity.table_name,
                                                    total_bytes = capacity.total_bytes,
                                                    live_tuples = capacity.live_tuples,
                                                    "STO-34b capacity threshold exceeded; review archival or further partitioning"
                                                );
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        warn!("Failed to collect DB table capacity metrics: {}", e);
                                    }
                                }
                            }
                            Err(e) => {
                                error!("Database maintenance failed: {}", e);
                            }
                        }
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::postgres::PgPoolOptions;
    use synapse_common::config::ServerConfig;

    /// 构造一个**永不连接**的 `Database`：`from_config` 只读配置、不碰连接池，
    /// 所以这里用 `connect_lazy` 就够 —— 这两个用例不该因为"本机没库"而跳过。
    fn offline_database() -> Arc<Database> {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .expect("connect_lazy 只解析 URL，不建立连接");
        Arc::new(Database::from_pool(pool, None))
    }

    /// `0` 的语义是「用默认间隔」，**不是**「禁用任务」。
    ///
    /// 这个区分很要紧：禁用走的是另一条路（`server/mod.rs` 的
    /// `global_maintenance_tasks_enabled` / `background_tasks_interval`），
    /// 而 `ServerConfig::default()` 里所有 interval 都是 `0` —— 如果把 0 当成"关掉"，
    /// 默认配置的部署会在无声无息中失去健康检查、池指标、性能与完整性巡检。
    #[tokio::test]
    async fn from_config_treats_zero_intervals_as_defaults_not_disabled() {
        let tasks = ScheduledTasks::from_config(offline_database(), &ServerConfig::default(), None);

        assert_eq!(
            tasks.health_check_interval,
            Duration::from_secs(DEFAULT_HEALTH_CHECK_INTERVAL_SECS),
            "0 必须回落默认值，而不是被当成禁用"
        );
        assert_eq!(tasks.pool_metrics_update_interval, Duration::from_secs(DEFAULT_POOL_METRICS_UPDATE_INTERVAL_SECS));
        assert_eq!(tasks.performance_check_interval, Duration::from_secs(DEFAULT_PERFORMANCE_CHECK_INTERVAL_SECS));
        assert_eq!(tasks.integrity_check_interval, Duration::from_secs(DEFAULT_INTEGRITY_CHECK_INTERVAL_SECS));
        assert_eq!(tasks.maintenance_interval, Duration::from_secs(DEFAULT_MAINTENANCE_INTERVAL_SECS));
    }

    /// 显式配置必须**逐字段**生效（五条独立分支，写错一个就会让某类巡检按错误的频率跑）。
    #[tokio::test]
    async fn from_config_uses_each_configured_interval_verbatim() {
        let config = ServerConfig {
            health_check_interval_secs: 7,
            pool_metrics_update_interval_secs: 8,
            performance_check_interval_secs: 9,
            integrity_check_interval_secs: 10,
            maintenance_interval_secs: 11,
            ..ServerConfig::default()
        };
        let tasks = ScheduledTasks::from_config(offline_database(), &config, None);

        assert_eq!(tasks.health_check_interval, Duration::from_secs(7));
        assert_eq!(tasks.pool_metrics_update_interval, Duration::from_secs(8));
        assert_eq!(tasks.performance_check_interval, Duration::from_secs(9));
        assert_eq!(tasks.integrity_check_interval, Duration::from_secs(10));
        assert_eq!(tasks.maintenance_interval, Duration::from_secs(11));
    }

    /// 台账初值必须是"还没有结果"，而不是"结果是空的/健康的"。
    ///
    /// `None` 与 `Some(默认零值报表)` 的差别会被消费方当成"跑过一次且一切正常"，
    /// 那样一旦巡检真的从未运行，监控面板也不会露馅。
    #[tokio::test]
    async fn new_scheduler_reports_no_results_yet() {
        let tasks = ScheduledTasks::from_config(offline_database(), &ServerConfig::default(), None);

        assert!(tasks.last_health_status.try_read().expect("未被争用").is_none());
        assert!(tasks.last_performance_metrics.try_read().expect("未被争用").is_none());
        assert!(tasks.last_integrity_report.try_read().expect("未被争用").is_none());
        assert!(tasks.last_maintenance_report.try_read().expect("未被争用").is_none());
    }

    /// 关闭信号必须让**全部**五个后台任务退出。
    ///
    /// 这条断言在 `start_all` 返回句柄之前**写不出来**：`CancellationToken` 只负责发信号，
    /// 没有任何可等待的对象 ⇒ "任务是不是真退出了"不可观测（连"还在跑但恰好没 tick"
    /// 都区分不了）。见 `docs/audit/TEST_COMPROMISE_AUDIT_2026-10-25.md` §3.1.2。
    ///
    /// 用**已取消**的 token 启动：五个任务的第一处 `select!` 都是 `biased` + `shutdown.cancelled()`
    /// 在前，所以它们应在第一次被调度时就退出 —— 既不去连库，也不写台账。
    #[tokio::test]
    async fn shutdown_cancels_every_task_before_first_tick() {
        let tasks = ScheduledTasks::from_config(offline_database(), &ServerConfig::default(), None);
        let shutdown = CancellationToken::new();
        shutdown.cancel();

        let handles = tasks.start_all(shutdown.clone());
        assert_eq!(handles.len(), 5, "start_all 必须暴露全部五个后台任务，否则有任务在关闭时无人可等");

        for (index, handle) in handles.into_iter().enumerate() {
            match tokio::time::timeout(Duration::from_secs(5), handle).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => panic!("第 {index} 个后台任务 panic 而非干净退出: {error}"),
                Err(_) => panic!(
                    "第 {index} 个后台任务在取消后 5s 内没有退出 —— 检查它的 select! 是否漏了 \
                     `biased; shutdown.cancelled()` 分支，或 grace 期 sleep 没有与取消竞争"
                ),
            }
        }

        // 走了取消路径就不该写台账：写了说明它先跑了一次真实巡检（那要连库）。
        assert!(tasks.last_health_status.try_read().expect("未被争用").is_none());
        assert!(tasks.last_performance_metrics.try_read().expect("未被争用").is_none());
        assert!(tasks.last_integrity_report.try_read().expect("未被争用").is_none());
        assert!(tasks.last_maintenance_report.try_read().expect("未被争用").is_none());
    }
}
