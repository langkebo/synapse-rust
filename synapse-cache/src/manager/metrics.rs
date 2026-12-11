//! 指标句柄注册与按 key 归类的 cache 操作计数（W7+ / P2-5）。

use crate::rate_limit_metrics::RateLimitMetrics;

use super::CacheManager;

impl CacheManager {
    /// W7+: 取限流指标句柄，首次调用时向 `collector` 注册 6 个 counter。
    ///
    /// 注册只在进程生命周期内发生一次；之后 `get_or_init` 是一次原子读，
    /// `inc()` 是 `AtomicU64::fetch_add(Relaxed)`——热路径无锁、无全局
    /// mutex 争用。
    ///
    /// **不要**改成每次调用都 `register_counter*`：`MetricsCollector` 的
    /// registry 是覆盖语义的 `HashMap`，反复注册会把旧句柄踢出 registry，
    /// 使 registry 里的值与已发出的计数永久分叉。
    pub fn rate_limit_metrics(&self, collector: &synapse_common::metrics::MetricsCollector) -> &RateLimitMetrics {
        self.rate_limit_metrics.get_or_init(|| RateLimitMetrics::new(collector))
    }

    /// W7+: 把 Redis 熔断器接到 `collector` 上（幂等，重复调用无副作用）。
    ///
    /// `CircuitBreaker::new` 不知道 collector 的存在，指标句柄要在构造后
    /// 注入——这里就是那个注入点，由 `AppState::new` 在启动时调用一次。
    /// 没有这一步，`circuit_breaker_requests_total_*` 与
    /// `circuit_breaker_state` 永远不会被注册（埋了探针没接采集器）。
    ///
    /// Redis 未启用时无熔断器可接，静默跳过。
    pub fn attach_circuit_breaker_metrics(&self, collector: &synapse_common::metrics::MetricsCollector) {
        self.circuit_breaker_metrics_attached.get_or_init(|| {
            if let Some(redis) = self.redis.as_ref() {
                redis.get_circuit_breaker().attach_metrics(collector, "redis");
            }
        });
    }

    /// Records one cache operation into `cache_operations_total`
    /// (+ `record_cache_operation` 的 hit/miss 计数，P2-5)。
    ///
    /// `cache_type` is the key's namespace prefix (`room_state:…` → `room_state`), which is
    /// what the Grafana hit-rate panel groups by; keys without a namespace report `other`.
    /// `backend` says whether L2 (Redis) was in play. Best-effort: no global metrics handle
    /// (unit tests, tools) ⇒ no-op, and it never fails a cache call.
    ///
    /// Scope: the single-key `get`/`get_checked`/`set`/`set_checked`/`delete` paths. Batch
    /// variants issue one operation per *call*, not per key, so their totals are a lower bound.
    pub(super) fn note_cache_operation(&self, key: &str, operation: &str, result: &str) {
        let Some(metrics) = synapse_common::server_metrics::global_server_metrics() else {
            return;
        };
        if operation == "get" {
            metrics.record_cache_operation(result == "hit");
        }
        let cache_type = key.split(':').next().filter(|prefix| !prefix.is_empty()).unwrap_or("other");
        metrics.record_cache_operation_labeled(
            cache_type,
            if self.use_redis { "redis" } else { "memory" },
            operation,
            result,
        );
    }
}
