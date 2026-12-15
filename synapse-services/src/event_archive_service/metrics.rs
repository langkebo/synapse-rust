//! Prometheus metrics for the ARCH-04 event archive pipeline.

use std::sync::Arc;

use synapse_common::metrics::{Counter, Gauge, Histogram, MetricsCollector};

use super::{current_timestamp_millis, ArchiveCycleSummary};

#[derive(Clone)]
pub(crate) struct EventArchiveMetrics {
    runs_total: Counter,
    exported_rows_total: Counter,
    exported_bytes_total: Counter,
    deleted_rows_total: Counter,
    failures_total: Counter,
    pending_manifests: Gauge,
    lag_seconds: Gauge,
    last_run_ts: Gauge,
    last_duration_ms: Gauge,
    cycle_duration_ms: Histogram,
}

impl EventArchiveMetrics {
    pub(crate) fn new(metrics: &Arc<MetricsCollector>) -> Self {
        Self {
            runs_total: metrics.register_counter("event_archive_runs_total".to_string()),
            exported_rows_total: metrics.register_counter("event_archive_exported_rows_total".to_string()),
            exported_bytes_total: metrics.register_counter("event_archive_exported_bytes_total".to_string()),
            deleted_rows_total: metrics.register_counter("event_archive_deleted_rows_total".to_string()),
            failures_total: metrics.register_counter("event_archive_failures_total".to_string()),
            pending_manifests: metrics.register_gauge("event_archive_pending_manifests".to_string()),
            lag_seconds: metrics.register_gauge("event_archive_lag_seconds".to_string()),
            last_run_ts: metrics.register_gauge("event_archive_last_run_ts".to_string()),
            last_duration_ms: metrics.register_gauge("event_archive_last_duration_ms".to_string()),
            cycle_duration_ms: metrics.register_histogram("event_archive_cycle_duration_ms".to_string()),
        }
    }

    pub(crate) fn observe_cycle(
        &self,
        summary: &ArchiveCycleSummary,
        pending_remaining: usize,
        lag_seconds: f64,
        duration_ms: f64,
    ) {
        self.runs_total.inc();
        self.exported_rows_total.inc_by(summary.exported_rows);
        self.exported_bytes_total.inc_by(summary.exported_bytes);
        self.deleted_rows_total.inc_by(summary.deleted_rows);
        self.failures_total.inc_by(summary.failed_rooms as u64);
        self.pending_manifests.set(pending_remaining as f64);
        self.lag_seconds.set(lag_seconds);
        self.last_run_ts.set(current_timestamp_millis() as f64);
        self.last_duration_ms.set(duration_ms);
        self.cycle_duration_ms.observe(duration_ms);
    }
}
