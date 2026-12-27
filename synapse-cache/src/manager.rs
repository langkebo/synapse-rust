//! Cache coordinator (`CacheManager`), split by responsibility.
//!
//! This module root keeps only the shared state (`CacheManager` and its fields)
//! and re-exports; the inherent methods live in sibling files grouped by the
//! tier or subsystem they touch (L1/L2 reads and writes, tombstones, tokens,
//! locks, rate limiting, metrics).

use super::{local::LocalCache, remote::RedisCache};
use crate::invalidation::CacheInvalidationManager;
use crate::rate_limit_metrics::RateLimitMetrics;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

mod batch;
mod client_nonce;
mod construct;
mod counters;
mod local_ops;
mod locks;
mod metrics;
mod rate_limit;
mod raw;
mod redis_ops;
mod store;
mod token;
mod tombstones;

use rate_limit::LocalRateLimitState;
use tombstones::Tombstones;

pub use client_nonce::NonceClaim;
pub use rate_limit::RateLimitDecision;

/// Per-key single-flight guard type used by `get_or_fetch`.
pub(crate) type SingleFlightMap = Arc<tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>;

/// Central cache coordinator combining a local in-process cache (L1) with optional Redis (L2).
///
/// `CacheManager` provides `get` / `set` / `remove` / `get_or_fetch` / `try_acquire_lock`
/// operations that first consult the local moka cache and optionally fall through to Redis.
/// Cross-instance invalidation is handled via [`CacheInvalidationManager`].
#[derive(Clone, Debug)]
pub struct CacheManager {
    pub(crate) local: LocalCache,
    pub(crate) redis: Option<Arc<RedisCache>>,
    pub(crate) use_redis: bool,
    rate_limit_local: Arc<moka::sync::Cache<String, LocalRateLimitState>>,
    /// 无 Redis 时的进程内 nonce 防重放表（`key -> 过期时刻`），仅单实例有效。
    pub(crate) client_nonces_local: Arc<parking_lot::Mutex<HashMap<String, std::time::Instant>>>,
    invalidation_manager: Option<Arc<CacheInvalidationManager>>,
    local_cache_ttl: Duration,
    /// Per-key single-flight guards used by `get_or_fetch` to prevent cache
    /// stampede when a hot key expires. Each entry is an `Arc<Mutex<()>>` that
    /// serializes concurrent fetches for the same key.
    in_flight: SingleFlightMap,
    /// W7+: 限流指标的 counter 句柄缓存。跟随 `CacheManager` 生命周期
    /// （进程内单例 / 测试逐实例隔离），**不用全局 `static`**——全局
    /// OnceLock 会把句柄绑死在第一个见到的 collector 上，测试间互相污染。
    rate_limit_metrics: OnceLock<RateLimitMetrics>,
    /// W7+: 熔断器指标是否已注入（幂等标记，不持有数据）。
    circuit_breaker_metrics_attached: OnceLock<()>,
    /// 删除失败后打上墓碑的 key 集合（见 [`CacheManager::record_delete_outcome`]）。
    ///
    /// 无 TTL 是刻意的：墓碑唯一的摘除条件是「该键的 L2 旧值确实被覆盖或删除」，
    /// 也就是下一次成功的 `set`/`delete`。若用固定 TTL，过期后残留的 L2 旧值会
    /// 被再次读回——那只是把问题推迟了 TTL 那么久。
    ///
    /// 集合本身有容量上限（`tombstones::MAX_TOMBSTONES`），避免 Redis 长期故障时无界增长。
    tombstones: Arc<parking_lot::RwLock<Tombstones>>,
}
