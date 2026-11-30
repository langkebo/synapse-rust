use crate::common::config::Config;
use opentelemetry_sdk::trace::SdkTracerProvider as TracerProvider;
use std::sync::Arc;

/// Guard that shuts down telemetry on drop.
///
/// Holds the `TelemetryService` so that its `shutdown()` method is called
/// when the guard goes out of scope (typically at the end of `main`).
pub struct TracingGuard {
    telemetry_service: Arc<synapse_services::telemetry_service::TelemetryService>,
}

impl Drop for TracingGuard {
    fn drop(&mut self) {
        self.telemetry_service.shutdown();
    }
}

/// Initialize OpenTelemetry tracing/metrics and the global `tracing` subscriber.
///
/// Returns a [`TracingGuard`] that must be kept alive for the lifetime of the
/// process — dropping it triggers graceful telemetry shutdown.
pub fn init_telemetry(config: &Config) -> TracingGuard {
    let telemetry_service = Arc::new(synapse_services::telemetry_service::TelemetryService::new(
        Arc::new(config.telemetry.clone()),
        Arc::new(config.prometheus.clone()),
    ));

    let tracer_provider: Option<TracerProvider> = match telemetry_service.initialize() {
        Ok(p) => p,
        Err(e) => {
            // telemetry 初始化失败不影响主流程（OTLP exporter 可能网络不可达），
            // 用 eprintln! 确保用户立即看到，tracing::error! 此时可能尚未 setup。
            eprintln!("Failed to initialize telemetry: {e}");
            None
        }
    };

    if let Err(e) = crate::common::logging::init_logging(&config.logging, tracer_provider.as_ref()) {
        // init_logging 失败会返回 Err 且 tracing subscriber 可能已部分 setup。
        // 用 tracing::error! 记录结构化错误，便于日志聚合和排查。
        tracing::error!("Failed to initialize logging: {e}");
        std::process::exit(1);
    }

    TracingGuard { telemetry_service }
}
