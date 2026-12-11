//! Redis 优先、进程内降级的令牌桶限流。

use moka::ops::compute::Op;
use std::cell::Cell;
use synapse_common::ApiError;

use super::CacheManager;

impl CacheManager {
    /// Token-bucket rate limiter backed by Redis.
    ///
    /// # Architecture
    ///
    /// Dual-tier design — two tiers of state for cross-instance sharing:
    /// 1. **L1: local memory** (moka). Process-local only. Cheap, O(1).
    /// 2. **L2: Redis** (Lua script). Shared across all server instances +
    ///    survives restarts. Used for IP-level, `/sync` and sliding-sync
    ///    token buckets.
    ///
    /// Dispatch:
    /// - `redis` present → hit Redis directly (no L1 cache for rate-limit
    ///   state). Redis Lua does HINCRBY + TTL atomically.
    /// - `redis` absent → fall back to L1 local moka bucket. Only correct
    ///   in single-instance deployments; multi-worker would see each
    ///   instance with its own independent bucket.
    ///
    /// Why two tiers? The rate-limit key encodes either an IP, a user+device
    /// pair, or a user+device+kind triple — all of which must be shared
    /// across worker processes so that burst limits are enforced at the
    /// deployment level, not per-instance.
    ///
    /// `fail_open` / `fail_closed` decision is made upstream in the
    /// middleware layer; this function only returns a `Result` with the
    /// Redis error when the Lua script could not be run.
    pub async fn rate_limit_token_bucket_take(
        &self,
        key: &str,
        rate_per_second: u32,
        burst_size: u32,
    ) -> Result<RateLimitDecision, ApiError> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_else(|_| std::time::Duration::from_secs(0))
            .as_millis() as u64;

        let ttl_seconds = {
            let rate = rate_per_second.max(1) as u64;
            let burst = burst_size.max(1) as u64;
            (burst.saturating_mul(2).saturating_div(rate)).max(60)
        };

        if self.use_redis {
            if let Some(redis) = &self.redis {
                return Ok(redis.token_bucket_take(key, now_ms, rate_per_second, burst_size, ttl_seconds).await?);
            }
        }

        // Local in-memory fallback: rate-limit state is NOT shared across workers.
        // Log a one-time warning so operators are aware of the inconsistency risk.
        {
            static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(
                    "Rate limiting is using in-memory token bucket (Redis not available). \
                     In multi-worker deployments, rate-limit state will NOT be shared across workers. \
                     Enable Redis for consistent rate limiting."
                );
            }
        }

        // 审计 #3：整个「读状态 → 补充 → 判定 → 扣减 → 写回」必须在单次原子操作内完成。
        //
        // 此前是 `get` 与 `insert` 两步分离。moka 保证单个操作线程安全，但不保证
        // read-modify-write 序列。Tokio 多线程 runtime 下同一 key 的并发请求跑在不同
        // worker 线程，可以同时读到 `tokens >= 1.0` 并全部放行，把 burst 上限放大到
        // 接近并发数——而这恰恰发生在 Redis 不可用、后端已经不健康、最需要限流生效的
        // 时刻。注意 `get`/`insert` 之间没有 `.await` 并不能排除该问题：不同 worker
        // 线程之间是真正并行的。
        //
        // `and_compute_with` 用 key 级锁把同一 key 的 compute 串行化，读改写之间不再
        // 存在窗口。它的闭包只能回传 `Op`，无法直接带出判定结果，所以用一个 `Cell`
        // 把决策带回来（闭包同步执行于调用线程，`RateLimitDecision` 是 `Copy`）。
        let decision = Cell::new(RateLimitDecision { allowed: false, retry_after_seconds: 0, remaining: 0 });

        drop(self.rate_limit_local.entry_by_ref(key).and_compute_with(|existing| {
            let prev = existing
                .map_or(LocalRateLimitState { tokens: burst_size as f64, last_ms: now_ms }, |entry| entry.into_value());

            let delta_ms = now_ms.saturating_sub(prev.last_ms);
            let refill = (delta_ms as f64 / 1000.0) * (rate_per_second as f64);
            let mut tokens = (prev.tokens + refill).min(burst_size as f64);
            let allowed = tokens >= 1.0;
            let retry_after_seconds = if allowed || rate_per_second == 0 {
                0
            } else {
                ((1.0 - tokens) / (rate_per_second as f64)).ceil().max(1.0) as u64
            };
            if allowed {
                tokens -= 1.0;
            }

            decision.set(RateLimitDecision { allowed, retry_after_seconds, remaining: tokens.floor().max(0.0) as u32 });

            Op::Put(LocalRateLimitState { tokens, last_ms: now_ms })
        }));

        Ok(decision.get())
    }
}

/// Rate-limit decision returned by [`CacheManager::rate_limit_token_bucket_take`].
///
/// This is stored inside the `pub struct` so callers can inspect all fields directly
/// without the crate exposing any interior mutability.
#[derive(Debug, Clone, Copy)]
pub struct RateLimitDecision {
    /// `true` if the request is within the rate budget and should be allowed.
    pub allowed: bool,
    /// Seconds the caller should wait before retrying after a `!allowed` decision.
    pub retry_after_seconds: u64,
    /// Tokens remaining in the bucket after this take (clamped at 0).
    pub remaining: u32,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct LocalRateLimitState {
    tokens: f64,
    last_ms: u64,
}

/// 审查 #6：本地限流桶（Redis 不可用时的降级路径）的容量与 TTL 上限。
/// 此前用无界 `HashMap`，攻击者用随机 IP/账号即可让桶无限增长导致 OOM。
/// 改用带容量 + TTL 的 moka cache 自动驱逐。
const RATE_LIMIT_LOCAL_MAX_ENTRIES: u64 = 100_000;
const RATE_LIMIT_LOCAL_TTL_SECS: u64 = 300;

pub(super) fn new_rate_limit_local_cache() -> moka::sync::Cache<String, LocalRateLimitState> {
    moka::sync::Cache::builder()
        .max_capacity(RATE_LIMIT_LOCAL_MAX_ENTRIES)
        .time_to_live(std::time::Duration::from_secs(RATE_LIMIT_LOCAL_TTL_SECS))
        .build()
}
