//! Prometheus `/metrics` 抓取端点：鉴权策略、渲染与 appservice 调度器指标。
//!
//! 从 `src/server/mod.rs` 抽出（RD-10）：这部分只服务于独立监听端口的
//! `/metrics` 路由，与主 HTTP/联邦监听的生命周期无关。

use axum::{
    extract::State,
    http::{header::CONTENT_TYPE, Request},
    middleware::Next,
    response::IntoResponse,
    Extension,
};
use std::sync::Arc;
use synapse_web::routes::telemetry::{summarize_appservice_scheduler_metrics, AppserviceSchedulerTelemetrySummary};

#[derive(Clone)]
pub(crate) struct PrometheusMetricsState {
    pub(crate) metrics: Arc<crate::common::metrics::MetricsCollector>,
    pub(crate) app_service_manager: Arc<synapse_services::application_service::ApplicationServiceManager>,
}

/// `/metrics` 抓取端点的访问策略（SEC-04）。
///
/// 三态而不是"有 token 就校验、没 token 就放行"：未配置任何凭据时**默认拒绝**，
/// 匿名可读必须由 `prometheus.public = true` 显式声明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PrometheusAuth {
    /// 必须携带 `Authorization: Bearer <token>`。
    Token(String),
    /// 运维显式声明"允许匿名抓取"。
    Public,
    /// 无任何凭据 —— 拒绝所有请求（fail-closed）。
    Disabled,
}

impl PrometheusAuth {
    /// 从进程环境与配置解析策略。
    ///
    /// 优先级：`PROMETHEUS_AUTH_TOKEN` > `PROMETHEUS_AUTH_TOKEN_FILE` > `prometheus.public` > 拒绝。
    pub(crate) fn from_env(public: bool) -> Self {
        let token = std::env::var("PROMETHEUS_AUTH_TOKEN").ok().filter(|s| !s.is_empty()).or_else(token_from_file);
        Self::resolve(token, public)
    }

    /// 纯函数形式的决策逻辑（便于测试，不读全局状态）。
    pub(crate) fn resolve(token: Option<String>, public: bool) -> Self {
        match token {
            Some(token) => Self::Token(token),
            None if public => Self::Public,
            None => Self::Disabled,
        }
    }

    /// 给定请求的 `Authorization` 头，判断是否放行。
    pub(crate) fn allows(&self, authorization: Option<&str>) -> bool {
        match self {
            // SEC-04 / 5-R1: compare in constant time so response latency does
            // not leak how many leading bytes of the token matched.
            Self::Token(expected) => {
                authorization.and_then(|header| header.strip_prefix("Bearer ")).is_some_and(|presented| {
                    synapse_common::crypto::constant_time_eq(presented.as_bytes(), expected.as_bytes())
                })
            }
            Self::Public => true,
            Self::Disabled => false,
        }
    }
}

/// 从 `PROMETHEUS_AUTH_TOKEN_FILE` 指向的文件读取 token（Docker secrets 挂载方式）。
fn token_from_file() -> Option<String> {
    let path = std::env::var("PROMETHEUS_AUTH_TOKEN_FILE").ok().filter(|s| !s.is_empty())?;
    match std::fs::read_to_string(&path) {
        Ok(contents) => {
            let token = contents.trim();
            if token.is_empty() {
                tracing::warn!(path = %path, "PROMETHEUS_AUTH_TOKEN_FILE is empty; treating as unset");
                None
            } else {
                Some(token.to_string())
            }
        }
        Err(error) => {
            tracing::warn!(path = %path, error = %error, "failed to read PROMETHEUS_AUTH_TOKEN_FILE");
            None
        }
    }
}

/// Prometheus metrics endpoint middleware — requires Bearer token if configured.
///
/// When `PROMETHEUS_AUTH_TOKEN` env var is set, all `/metrics` requests must include
/// `Authorization: Bearer <token>` header. Without any credential configured the
/// endpoint is fail-closed (401) unless `prometheus.public = true` opts in to
/// anonymous scraping. This prevents unauthenticated access to internal metrics
/// (CPU, memory, request counts).
pub(crate) async fn prometheus_auth_middleware(
    Extension(prometheus_auth): Extension<PrometheusAuth>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<impl IntoResponse, axum::http::StatusCode> {
    let authorization =
        req.headers().get(axum::http::header::AUTHORIZATION).and_then(|h| h.to_str().ok()).map(|s| s.to_string());

    if prometheus_auth.allows(authorization.as_deref()) {
        Ok(next.run(req).await)
    } else {
        Err(axum::http::StatusCode::UNAUTHORIZED)
    }
}

pub(crate) async fn render_prometheus_metrics(State(state): State<PrometheusMetricsState>) -> impl IntoResponse {
    let mut rendered = state.metrics.to_prometheus_format_with_thread_cpu();

    match state.app_service_manager.get_statistics().await {
        Ok(appservice_statistics) => {
            let summary = summarize_appservice_scheduler_metrics(&appservice_statistics);
            rendered.push_str(&render_appservice_scheduler_prometheus_metrics(&summary));
        }
        Err(error) => {
            ::tracing::warn!(error = %error, "Failed to collect appservice scheduler metrics for Prometheus output");
        }
    }

    ([(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")], rendered)
}

pub(crate) fn render_appservice_scheduler_prometheus_metrics(summary: &AppserviceSchedulerTelemetrySummary) -> String {
    let mut output = String::new();
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_total_services",
        "Number of registered application services included in scheduler telemetry",
        summary.total_services as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_available_services",
        "Number of application services with scheduler state available",
        summary.scheduler_available_services as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_backoff_services",
        "Number of application services currently observed in retry backoff",
        summary.services_in_backoff as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_capacity_limited_services",
        "Number of application services most recently limited by scheduler capacity",
        summary.services_capacity_limited as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_services_with_pending_transactions",
        "Number of application services with pending transactions",
        summary.services_with_pending_transactions as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_pending_events",
        "Aggregated pending event count across application services",
        summary.total_pending_events as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_pending_transactions",
        "Aggregated pending transaction count across application services",
        summary.total_pending_transactions as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_success_count",
        "Aggregated scheduler success count across application services",
        summary.total_success_count as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_failure_count",
        "Aggregated scheduler failure count across application services",
        summary.total_failure_count as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_backoff_count",
        "Aggregated scheduler backoff count across application services",
        summary.total_backoff_count as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_capacity_limited_count",
        "Aggregated scheduler capacity-limited count across application services",
        summary.total_capacity_limited_count as f64,
    );
    append_prometheus_gauge(
        &mut output,
        "synapse_appservice_scheduler_in_flight_count",
        "Aggregated scheduler in-flight count across application services",
        summary.total_in_flight_count as f64,
    );
    output
}

fn append_prometheus_gauge(output: &mut String, name: &str, help: &str, value: f64) {
    output.push_str(&format!("# HELP {name} {help}\n"));
    output.push_str(&format!("# TYPE {name} gauge\n"));
    output.push_str(&format!("{name} {value}\n"));
}
