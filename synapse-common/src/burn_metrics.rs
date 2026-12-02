//! 阅后即焚（burn-after-read）redaction 指标。
//!
//! 这组指标从 [`crate::server_metrics::ServerMetrics`] 中拆出：该文件已触发行数
//! 棘轮（grandfathered），不再允许增长，因此用独立的嵌套结构承载新指标。

use crate::metrics::{Counter, DynamicCounterTemplate, MetricsCollector};

/// 到期焚毁 redaction 的观测指标。
pub struct BurnMetrics {
    /// redaction 处理结果计数，标签 `result` ∈ `success` / `failure` / `dry_run`。
    pub redaction_total: DynamicCounterTemplate,
    /// 到期扫描累计发现的待处理焚毁条数。
    pub sweep_expired_total: Counter,
}

impl BurnMetrics {
    /// 在采集器上注册两组指标。
    pub fn register(collector: &MetricsCollector) -> Self {
        Self {
            redaction_total: collector
                .create_dynamic_counter_template("burn_redaction_total".to_string(), vec!["result"]),
            sweep_expired_total: collector.register_counter("burn_sweep_expired_total".to_string()),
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
}
