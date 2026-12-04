//! 阅后即焚（burn-after-read）redaction 指标。
//!
//! 这组指标从 [`crate::server_metrics::ServerMetrics`] 中拆出：该文件已触发行数
//! 棘轮（grandfathered），不再允许增长，因此用独立的嵌套结构承载新指标。

use crate::metrics::{Counter, DynamicCounterTemplate, DynamicGaugeTemplate, MetricsCollector};

/// 到期焚毁 redaction 的观测指标。
pub struct BurnMetrics {
    /// redaction 处理结果计数，标签 `result` ∈ `success` / `failure` / `dry_run`。
    pub redaction_total: DynamicCounterTemplate,
    /// 到期扫描累计发现的待处理焚毁条数。
    pub sweep_expired_total: Counter,
    /// 媒体清理结果计数，标签 `result` ∈ `success` / `failure`（B16）。
    pub media_purge_total: DynamicCounterTemplate,
    /// redaction job 队列深度，标签 `state` ∈ `queued` / `redacting` /
    /// `dry_run` / `done` / `failed`（B16）。
    pub redaction_jobs: DynamicGaugeTemplate,
    /// 卡在 `redacting` 被回收的 job 累计数（B16）。
    pub stale_reclaimed_total: Counter,
    /// 因 dry-run 暂缓、尚未真正撤回的 job 累计数（B16）。
    pub dry_run_deferred_total: Counter,
    /// 「回执已到但焚毁调度重试耗尽」的累计数（B28）。
    ///
    /// 这类消息不会有 pending 行，sweep 不会自动补齐，只能靠告警后人工补偿，
    /// 因此必须可观测，不能只留一行 error 日志。
    pub schedule_failure_total: Counter,
}

impl BurnMetrics {
    /// 在采集器上注册全部指标。
    pub fn register(collector: &MetricsCollector) -> Self {
        Self {
            redaction_total: collector
                .create_dynamic_counter_template("burn_redaction_total".to_string(), vec!["result"]),
            sweep_expired_total: collector.register_counter("burn_sweep_expired_total".to_string()),
            media_purge_total: collector
                .create_dynamic_counter_template("burn_media_purge_total".to_string(), vec!["result"]),
            redaction_jobs: collector.create_dynamic_gauge_template("burn_redaction_jobs".to_string(), vec!["state"]),
            stale_reclaimed_total: collector.register_counter("burn_stale_reclaimed_total".to_string()),
            dry_run_deferred_total: collector.register_counter("burn_dry_run_deferred_total".to_string()),
            schedule_failure_total: collector.register_counter("burn_schedule_failure_total".to_string()),
        }
    }

    /// 记录一次 redaction 结果（`success` / `failure` / `dry_run`）。
    ///
    /// 调用点：`burn_after_read_service::redact::process_burn_redactions`。
    pub fn record_redaction(&self, result: &str) {
        self.redaction_total.observe(&[result]);
    }

    /// 记录一轮到期扫描发现的待处理焚毁条数（0 不写入，避免空转噪音）。
    ///
    /// 调用点：`burn_after_read_service::sweep::process_expired_burns`。
    pub fn record_sweep_expired(&self, count: usize) {
        if count > 0 {
            self.sweep_expired_total.inc_by(count as u64);
        }
    }

    /// 记录一次媒体清理结果（`success` / `failure`）。
    ///
    /// 调用点：`burn_after_read_service::media::purge_burn_media`。
    pub fn record_media_purge(&self, result: &str) {
        self.media_purge_total.observe(&[result]);
    }

    /// 设置某个 job 状态的队列深度。
    ///
    /// 调用点：`burn_after_read_service::redact::process_burn_redactions`。
    pub fn set_redaction_jobs(&self, state: &str, value: i64) {
        self.redaction_jobs.set(&[state], value as f64);
    }

    /// 记录一轮回收的 stale `redacting` job 数（0 不写入）。
    pub fn record_stale_reclaimed(&self, count: u64) {
        if count > 0 {
            self.stale_reclaimed_total.inc_by(count);
        }
    }

    /// 记录被 dry-run 暂缓的 job 数（0 不写入）。
    pub fn record_dry_run_deferred(&self, count: u64) {
        if count > 0 {
            self.dry_run_deferred_total.inc_by(count);
        }
    }

    /// 记录一次回执触发的焚毁调度重试耗尽（B28）。
    ///
    /// 调用点：`burn_after_read_service::consume::schedule_burn_on_read`。
    pub fn record_schedule_failure(&self) {
        self.schedule_failure_total.inc();
    }
}
