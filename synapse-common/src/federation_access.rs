//! 出站联邦请求统一观测入口 + 业务层钩子。
//!
//! 出站签名请求的唯一咽喉点是 `synapse_federation::FederationClient::send_signed_request`，
//! 它需要把「目标服务器 / 成功与否 / 响应耗时」同时交给两件事：
//!
//! 1. Prometheus 指标（`federation_requests_total` 等）；
//! 2. 业务层的联邦访问统计与自动拉黑（`federation_access_stats` 表，STO-23）。
//!
//! 但 `synapse-federation` 不能反向依赖 `synapse-services`（会形成依赖环），因此第 2 项
//! 走这里的进程级静态钩子：装配层安装实现，联邦层只负责上报。与
//! [`crate::server_metrics::install_global_server_metrics`] 同构——first-wins、幂等，
//! 且未安装时上报是空操作，钩子永远不是请求路径的负载相关依赖。

use std::sync::{Arc, OnceLock};

/// 出站联邦请求观测回调：`(目标服务器, 是否成功, 响应耗时毫秒)`。
///
/// `success` 的语义与 Prometheus 指标一致：远端返回 2xx 才算成功；远端 4xx/5xx 与
/// 传输失败都算失败。
pub type FederationAccessHook = dyn Fn(&str, bool, Option<f64>) + Send + Sync;

static FEDERATION_ACCESS_HOOK: OnceLock<Arc<FederationAccessHook>> = OnceLock::new();

/// 安装出站联邦请求观测钩子。
///
/// 幂等：首次安装生效，后续调用被忽略（与 `install_global_server_metrics` 一致）。
pub fn install_federation_access_hook(hook: Arc<FederationAccessHook>) {
    drop(FEDERATION_ACCESS_HOOK.set(hook));
}

/// 上报一次出站联邦请求结果；未安装钩子时为空操作。
pub fn record_federation_access(server_name: &str, success: bool, response_time_ms: Option<f64>) {
    if let Some(hook) = FEDERATION_ACCESS_HOOK.get() {
        hook(server_name, success, response_time_ms);
    }
}

/// 出站联邦请求的统一观测入口：Prometheus 指标 + 业务层钩子。
///
/// 两件事放在同一个函数里，是为了让联邦层只留一行调用——否则很容易出现「指标接了、
/// 访问统计忘接」的半接线状态。
pub fn observe_outbound_request(server_name: &str, response_time_ms: f64, success: bool) {
    if let Some(metrics) = crate::server_metrics::global_server_metrics() {
        metrics.record_federation_request(response_time_ms, success);
    }
    record_federation_access(server_name, success, Some(response_time_ms));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn installed_hook_receives_outbound_samples() {
        // first-wins 是进程级语义：若同一测试进程里钩子已被安装，本次安装会被忽略，
        // 此时不做计数断言（但上报路径仍必须可调用，不得 panic）。
        let will_install = FEDERATION_ACCESS_HOOK.get().is_none();
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        install_federation_access_hook(Arc::new(|server: &str, success: bool, ms: Option<f64>| {
            if server == "example.org" && success && ms == Some(12.5) {
                CALLS.fetch_add(1, Ordering::SeqCst);
            }
        }));

        observe_outbound_request("example.org", 12.5, true);

        if will_install {
            assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        }
    }
}
