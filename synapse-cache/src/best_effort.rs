//! 纯缓存写的失败承接（BE-10）。

use crate::error::CacheError;

/// L2（Redis）纯缓存写 fail-open：失败不影响正确性（DB 仍是权威来源），且
/// `RedisCache::with_circuit_breaker` 已在命令失败时 `error!` 并记录熔断/降级
/// 指标。这里只补一条带调用上下文的 `debug!`，既不重复刷 error 日志，也不用
/// `let _ =` 掩盖「失败是设计允许的」这一判断。
pub(crate) fn ignore_write_failure(result: Result<(), CacheError>, what: &str) {
    if let Err(e) = result {
        tracing::debug!(target: "cache", error = %e, "{what} failed (fail-open)");
    }
}
