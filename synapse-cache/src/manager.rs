use super::error::{CacheConfig, CacheError};
use super::{local::LocalCache, remote::RedisCache};
use crate::best_effort::ignore_write_failure;
use crate::invalidation::{
    CacheInvalidationConfig, CacheInvalidationManager, CacheInvalidationMessage, InvalidationType,
    CACHE_INVALIDATION_CHANNEL, DEFAULT_LOCAL_CACHE_TTL_SECS, DEFAULT_REDIS_CACHE_TTL_SECS,
};
use crate::rate_limit_metrics::RateLimitMetrics;
use deadpool_redis::Pool;
use moka::ops::compute::Op;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use synapse_common::claims::Claims;
use synapse_common::ApiError;

/// Per-key single-flight guard type used by `get_or_fetch`.
pub(crate) type SingleFlightMap = Arc<tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>;

/// 删除墓碑集合的最大容量（INF-04）。
///
/// Redis 长期不可用时 [`CacheManager::record_delete_outcome`] 会为每个删除失败的 key
/// 打墓碑，而墓碑只在「该键的 L2 旧值被成功覆盖/删除」后摘除。若 Redis 持续故障，
/// 集合会无界增长导致内存泄漏（OOM）。这里设硬上限，超限时按插入顺序（FIFO）淘汰
/// 最早的墓碑——极端长期故障下最多牺牲最旧 tombstone 的精确性，换取内存有界。
const MAX_TOMBSTONES: usize = 10_000;

/// 有界墓碑集合：`HashSet` 负责 O(1) 判存在，`VecDeque` 记录插入顺序用于 FIFO 淘汰。
///
/// `remove` 惰性删除（仅从 `set` 移除，不重建 `order`）；`insert` 在 `order` 超限时
/// 从队首淘汰并同步从 `set` 移除，因此 `order.len()` 恒 ≤ [`MAX_TOMBSTONES`]，`set`
/// 也相应有界。
#[derive(Debug, Default)]
struct Tombstones {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl Tombstones {
    fn new() -> Self {
        Self::default()
    }

    fn insert(&mut self, key: String) {
        if !self.set.insert(key.clone()) {
            return;
        }
        self.order.push_back(key);
        while self.order.len() > MAX_TOMBSTONES {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }

    fn remove(&mut self, key: &str) {
        self.set.remove(key);
    }

    fn contains(&self, key: &str) -> bool {
        self.set.contains(key)
    }
}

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
    /// 集合本身有容量上限（[`MAX_TOMBSTONES`]），避免 Redis 长期故障时无界增长。
    tombstones: Arc<parking_lot::RwLock<Tombstones>>,
}

impl CacheManager {
    /// Constructs a [`CacheManager`] that operates in local-only mode (no Redis).
    pub fn new(config: &CacheConfig) -> Self {
        Self {
            local: LocalCache::new(config),
            redis: None,
            use_redis: false,
            rate_limit_local: Arc::new(new_rate_limit_local_cache()),
            invalidation_manager: None,
            local_cache_ttl: Duration::from_secs(DEFAULT_LOCAL_CACHE_TTL_SECS),
            in_flight: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            rate_limit_metrics: OnceLock::new(),
            circuit_breaker_metrics_attached: OnceLock::new(),
            tombstones: Arc::new(parking_lot::RwLock::new(Tombstones::new())),
        }
    }

    /// Constructs a [`CacheManager`] backed by a Redis instance at `url`.
    pub fn with_redis(
        config: &synapse_common::config::RedisConfig,
        cache_config: &CacheConfig,
    ) -> Result<Self, redis::RedisError> {
        match RedisCache::new(config) {
            Ok(redis_cache) => {
                let pool = redis_cache.pool.clone();
                let redis_url = config.connection_url();
                let invalidation_config = CacheInvalidationConfig {
                    enabled: true,
                    channel_name: CACHE_INVALIDATION_CHANNEL.to_string(),
                    local_cache_ttl_secs: DEFAULT_LOCAL_CACHE_TTL_SECS,
                    redis_cache_ttl_secs: DEFAULT_REDIS_CACHE_TTL_SECS,
                    instance_id: format!("instance-{}", uuid::Uuid::new_v4()),
                    redis_url,
                };
                let invalidation_manager = Arc::new(CacheInvalidationManager::new(Some(pool), invalidation_config));

                Ok(Self {
                    local: LocalCache::new(cache_config),
                    redis: Some(Arc::new(redis_cache)),
                    use_redis: true,
                    rate_limit_local: Arc::new(new_rate_limit_local_cache()),
                    invalidation_manager: Some(invalidation_manager),
                    local_cache_ttl: Duration::from_secs(DEFAULT_LOCAL_CACHE_TTL_SECS),
                    in_flight: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
                    rate_limit_metrics: OnceLock::new(),
                    circuit_breaker_metrics_attached: OnceLock::new(),
                    tombstones: Arc::new(parking_lot::RwLock::new(Tombstones::new())),
                })
            }
            Err(e) => {
                // INF-01: 这里返回 `Ok(local-only)` 会让「显式启用 Redis 但初始化
                // 失败」的部署静默退化（缓存不共享、限流按实例计数）。调用方只能
                // 在 `enabled=false` 时选择本地模式；启用后失败必须显式上抛。
                tracing::error!("Failed to initialise Redis cache: {e}");
                Err(e)
            }
        }
    }

    /// Constructs a [`CacheManager`] backed by an existing Redis connection pool.
    pub fn with_redis_pool(pool: Pool, cache_config: &CacheConfig) -> Self {
        Self::with_redis_pool_and_url(pool, cache_config, "redis://127.0.0.1:6379")
    }

    /// Constructs a [`CacheManager`] with an explicit pool and Redis URL.
    pub fn with_redis_pool_and_url(pool: Pool, cache_config: &CacheConfig, redis_url: &str) -> Self {
        let redis_cache = RedisCache::from_pool(pool.clone());
        let invalidation_config = CacheInvalidationConfig {
            enabled: true,
            channel_name: CACHE_INVALIDATION_CHANNEL.to_string(),
            local_cache_ttl_secs: DEFAULT_LOCAL_CACHE_TTL_SECS,
            redis_cache_ttl_secs: DEFAULT_REDIS_CACHE_TTL_SECS,
            instance_id: format!("instance-{}", uuid::Uuid::new_v4()),
            redis_url: redis_url.to_string(),
        };
        let invalidation_manager = Arc::new(CacheInvalidationManager::new(Some(pool), invalidation_config));

        Self {
            local: LocalCache::new(cache_config),
            redis: Some(Arc::new(redis_cache)),
            use_redis: true,
            rate_limit_local: Arc::new(new_rate_limit_local_cache()),
            invalidation_manager: Some(invalidation_manager),
            local_cache_ttl: Duration::from_secs(DEFAULT_LOCAL_CACHE_TTL_SECS),
            in_flight: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            rate_limit_metrics: OnceLock::new(),
            circuit_breaker_metrics_attached: OnceLock::new(),
            tombstones: Arc::new(parking_lot::RwLock::new(Tombstones::new())),
        }
    }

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

    /// Starts the background subscription to cross-instance cache invalidation messages.
    pub fn start_invalidation_subscriber(&self) -> Result<(), ApiError> {
        if let Some(im) = &self.invalidation_manager {
            im.start_subscriber()?;
        }
        Ok(())
    }

    /// Returns a reference to the [`CacheInvalidationManager`] if pub/sub is configured.
    pub fn invalidation_manager(&self) -> Option<&Arc<CacheInvalidationManager>> {
        self.invalidation_manager.as_ref()
    }

    /// Returns the configured TTL for local (L1) cache entries.
    pub fn local_cache_ttl(&self) -> Duration {
        self.local_cache_ttl
    }

    /// Removes a specific key from the local (L1) cache.
    pub fn invalidate_local_key(&self, key: &str) {
        self.local.remove(key);
    }

    /// Returns all local cache keys that start with `prefix`.
    pub fn get_keys_with_prefix(&self, prefix: &str) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        // B2: only scan the instances that can hold a matching key. A key routed
        // to a namespace always carries that namespace's leading segment, so a
        // prefix that diverges from every segment cannot match it.
        if LocalCache::generic_may_match_prefix(prefix) {
            keys.extend(self.local.cache.iter().filter(|(k, _)| k.starts_with(prefix)).map(|(k, _)| k.to_string()));
        }
        for ns_name in LocalCache::namespaces_for_prefix(prefix) {
            if let Some(ns) = self.local.namespaces.get(ns_name) {
                keys.extend(ns.cache.iter().filter(|(k, _)| k.starts_with(prefix)).map(|(k, _)| k.to_string()));
            }
        }
        keys
    }

    /// Retrieves a raw string value from the local (L1) cache.
    pub fn get_local_raw(&self, key: &str) -> Option<String> {
        self.local.get_raw(key)
    }

    /// Removes all local keys matching a glob `pattern`.
    pub fn invalidate_local_pattern(&self, pattern: &str) {
        let matcher = |k: &str| {
            if pattern.contains('*') {
                let prefix = pattern.trim_end_matches('*');
                k.starts_with(prefix)
            } else {
                k.contains(pattern)
            }
        };

        // B2: a trailing-`*` pattern is a pure prefix query, so only the
        // instances that could hold a matching key need scanning. A `contains`
        // pattern (no `*`), or a malformed one with an inner `*` left after
        // trimming, has no usable prefix and falls back to a full scan.
        let narrow_prefix = if pattern.contains('*') {
            let prefix = pattern.trim_end_matches('*');
            if prefix.contains('*') {
                None
            } else {
                Some(prefix)
            }
        } else {
            None
        };

        let scan_generic = match narrow_prefix {
            Some(prefix) => LocalCache::generic_may_match_prefix(prefix),
            None => true,
        };
        if scan_generic {
            let keys_to_remove: Vec<String> =
                self.local.cache.iter().filter(|(k, _)| matcher(k)).map(|(k, _)| k.to_string()).collect();
            for key in keys_to_remove {
                self.local.remove(&key);
            }
        }

        let ns_names: Vec<&'static str> = match narrow_prefix {
            Some(prefix) => LocalCache::namespaces_for_prefix(prefix),
            None => self.local.namespaces.keys().copied().collect(),
        };
        for ns_name in ns_names {
            if let Some(ns) = self.local.namespaces.get(ns_name) {
                let ns_keys: Vec<String> =
                    ns.cache.iter().filter(|(k, _)| matcher(k)).map(|(k, _)| k.to_string()).collect();
                for key in ns_keys {
                    ns.deadlines.write().remove(&key);
                    ns.cache.remove(&key);
                }
            }
        }
    }

    /// Clears the entire local (L1) cache including all namespaces.
    pub fn invalidate_local_all(&self) {
        self.local.cache.invalidate_all();
        // D-2: 同时清空所有命名空间缓存
        for ns in self.local.namespaces.values() {
            ns.cache.invalidate_all();
            ns.deadlines.write().clear();
        }
    }

    /// Broadcasts a cache-invalidation event to all instances via Redis pub/sub.
    pub async fn broadcast_invalidation(&self, key: &str, invalidation_type: InvalidationType) -> Result<(), ApiError> {
        // PERF-08: 本地 L1 同步失效。Redis 订阅端会跳过本实例的自回声
        // （sender_instance == instance_id），不在这里处理本地就永远没人处理，
        // 调用方一旦忘记先删本地，本实例 L1 残留陈旧数据直到 TTL 过期。
        self.handle_invalidation_message(&CacheInvalidationMessage::new(
            key.to_string(),
            invalidation_type,
            String::new(),
        ));
        if let Some(im) = &self.invalidation_manager {
            im.broadcaster()
                .ok_or_else(|| ApiError::internal("Invalidation broadcaster not available"))?
                .broadcast_invalidation(key, invalidation_type)
                .await?;
        }
        Ok(())
    }

    /// Applies a cache-invalidation message to the local L1 cache.
    pub fn handle_invalidation_message(&self, msg: &CacheInvalidationMessage) {
        match msg.invalidation_type {
            InvalidationType::Key => {
                self.local.remove(&msg.key);
            }
            InvalidationType::Pattern => {
                self.invalidate_local_pattern(&msg.key);
            }
            InvalidationType::Prefix => {
                self.invalidate_local_pattern(&msg.key);
            }
            InvalidationType::All => {
                self.local.cache.invalidate_all();
                // D-2: 同时清空所有命名空间缓存
                for ns in self.local.namespaces.values() {
                    ns.cache.invalidate_all();
                    ns.deadlines.write().clear();
                }
            }
        }
    }

    /// Retrieves and validates a JWT from the cache. Returns `None` if absent or expired.
    pub async fn get_token(&self, token: &str) -> Option<Claims> {
        if let Some(claims) = self.local.get(token) {
            if claims.exp >= chrono::Utc::now().timestamp() {
                return Some(claims);
            }
            self.local.remove(token);
            return None;
        }

        if self.use_redis {
            if let Some(redis) = &self.redis {
                if let Some(val) = redis.get(token).await {
                    if let Ok(claims) = serde_json::from_str::<Claims>(&val) {
                        if claims.exp >= chrono::Utc::now().timestamp() {
                            self.local.set(token, &claims);
                            return Some(claims);
                        }
                        // 过期令牌清理失败需可观测（BE-10）；留一条过期记录本身无害。
                        if let Err(e) = redis.delete(token).await {
                            tracing::warn!(target: "cache", error = %e, "L2 expired token cleanup failed");
                        }
                        return None;
                    }
                }
            }
        }
        None
    }

    /// Caches a JWT with the given TTL in both L1 and L2.
    pub async fn set_token(&self, token: &str, claims: &Claims, ttl: u64) {
        // Update L1
        self.local.set(token, claims);
        // Update L2
        if self.use_redis {
            if let Some(redis) = &self.redis {
                if let Ok(val) = serde_json::to_string(claims) {
                    ignore_write_failure(redis.set(token, &val, ttl).await, "L2 token cache write");
                }
            }
        }
    }

    /// Revokes a JWT from all cache layers and broadcasts invalidation.
    pub async fn delete_token(&self, token: &str) {
        self.local.remove(token);
        if let Some(redis) = &self.redis {
            // 安全相关：令牌撤销（登出/刷新轮换/吊销）。Redis 删除失败不能再静默
            // 吞掉——被撤销的令牌若残留在跨实例缓存中，其它实例仍可能命中并接受，
            // 构成 fail-open（与 #13 登录锁定 fail-closed 原则一致，改为显式记录）。
            if let Err(e) = redis.delete(token).await {
                ::tracing::error!(target: "cache", error = %e, "Failed to delete revoked token from Redis cache");
            }
        }
        if let Err(e) = self.broadcast_invalidation(token, InvalidationType::Key).await {
            tracing::warn!("Failed to broadcast token invalidation: {}", e);
        }
    }

    /// Returns `Some(true/false)` if the user active flag is cached, `None` if not present.
    pub async fn is_user_active(&self, user_id: &str) -> Option<bool> {
        let key = format!("user:active:{user_id}");
        self.get::<bool>(&key).await.ok().flatten()
    }

    /// Caches the user-active flag (`active`) with the given TTL.
    pub async fn set_user_active(&self, user_id: &str, active: bool, ttl: u64) {
        let key = format!("user:active:{user_id}");
        if let Err(e) = self.set(&key, active, ttl).await {
            ::tracing::error!(target: "cache", "Failed to set user active status: {}", e);
        }
    }

    /// Stores a raw string value with an explicit TTL in both L1 and L2.
    ///
    /// **Best-effort contract**: the L1 write is unconditional, but an L2 (Redis)
    /// failure is logged and swallowed — this method cannot fail. That is the right
    /// trade-off for the de-duplication/payload caches that make up most callers, but
    /// it is **not** true that nothing written here is auth-relevant: `user:logout_all:*`
    /// (`auth/session.rs`) and `token:revocation_ok:*` (`auth/token.rs`) both go through
    /// this path. Those two are safe only because of what sits *behind* them — the logout
    /// marker is a fast path over a durable DB blacklist, and the revocation marker is a
    /// positive cache whose absence merely forces the DB checks — so a lost L2 write
    /// costs performance or cross-instance immediacy, never correctness. A caller whose
    /// value would be *authoritative* must not depend on this succeeding: give it a
    /// durable fallback first.
    pub async fn set_raw(&self, key: &str, value: &str, ttl: u64) {
        // D-1: L1 也按调用方 TTL 过期，与 L2 Redis 保持一致
        self.local.set_raw_with_ttl(key, value, Duration::from_secs(ttl));
        if let Some(redis) = &self.redis {
            if let Err(error) = redis.set(key, value, ttl).await {
                // Was `let _ =`: a Redis outage silently degraded cross-instance behaviour
                // with no trace in the logs at all.
                ::tracing::warn!(
                    target: "cache",
                    cache_key = %key,
                    %error,
                    "Failed to write cache entry to Redis; L1 updated, other instances will not see it"
                );
            } else {
                // The stale L2 entry (if any) has been overwritten, so a
                // tombstone is no longer needed.
                self.tombstones.write().remove(key);
            }
        } else {
            self.tombstones.write().remove(key);
        }
    }

    /// Retrieves a raw string value from L1 only (synchronous).
    ///
    /// # ⚠️ 调用约束（S-8 缓存对称铁律）
    ///
    /// **生产环境禁止在业务代码中调用此方法**。跨实例一致性场景必须使用
    /// [`get_raw_shared`](Self::get_raw_shared)，它会在 L1 未命中时回源
    /// Redis 并回填 L1，保证分布式部署下状态一致。
    ///
    /// **仅允许以下场景使用 `get_raw`：**
    /// - 单元测试 / 基准测试（单进程，无跨实例需求）
    /// - 性能计数器 / 临时状态（不要求跨实例一致）
    /// - 已明确确认不存在跨实例路由的纯本地状态
    ///
    /// **违规后果**：实例 A 写入的锁/缓存，实例 B 读取时 L1 未命中，
    /// 导致分布式锁失效、会话不一致、去重缓存击穿等严重问题。
    ///
    /// ## 对称约定
    /// - `set_raw` → 异步写 L1+L2（写两端）
    /// - `get_raw` → 同步读 L1（读一端，**仅限测试/局部状态**）
    /// - `get_raw_shared` → 异步读 L1→L2 并回填 L1（生产环境强制）
    /// - `delete` → 异步删 L1+L2
    pub fn get_raw(&self, key: &str) -> Option<String> {
        self.local.get_raw(key)
    }

    /// S7: Like `get_raw`, but falls back to L2 (Redis) on an L1 miss and
    /// backfills L1 on a hit.
    ///
    /// `set_raw` writes both L1 and L2, while synchronous `get_raw` only reads
    /// L1. Callers whose state must survive cross-instance routing, restarts,
    /// or local eviction (e.g. the sliding-sync presence/e2ee/to-device
    /// de-duplication keys) should use this async variant; a spurious L1 miss
    /// there is misread as "changed" and re-introduces the sync↔presence
    /// busy-loop the de-dup was meant to break.
    pub async fn get_raw_shared(&self, key: &str) -> Option<String> {
        // L1: Local Cache
        if let Some(val) = self.local.get_raw(key) {
            return Some(val);
        }

        // L2: Redis Cache — a tombstoned key means the last L2 delete failed,
        // so the entry still in Redis is the one the caller asked to drop.
        if self.use_redis && !self.is_tombstoned(key) {
            if let Some(redis) = &self.redis {
                if let Some((val, remaining_ttl)) = redis.get_with_ttl(key).await {
                    // Populate L1 so subsequent synchronous reads hit locally,
                    // honouring what is left of the L2 lifetime.
                    self.backfill_l1(key, &val, remaining_ttl);
                    return Some(val);
                }
            }
        }
        None
    }

    /// Removes a key from both cache layers.
    ///
    /// A failed L2 delete is **not** a no-op: the local copy is already gone, so
    /// the next read would fall through to Redis, read the entry that failed to
    /// delete, and backfill it into L1 — resurrecting the value the caller asked
    /// to drop. [`record_delete_outcome`](Self::record_delete_outcome) prevents
    /// that by tombstoning the key.
    pub async fn delete(&self, key: &str) {
        self.local.remove(key);
        if let Some(redis) = &self.redis {
            self.record_delete_outcome(key, redis.delete(key).await);
        }
        if let Err(e) = self.broadcast_invalidation(key, InvalidationType::Key).await {
            tracing::warn!("Failed to broadcast key invalidation: {}", e);
        }
    }

    /// Whether `key` is tombstoned, i.e. an L2 delete failed and the stale entry
    /// may still be readable from Redis.
    fn is_tombstoned(&self, key: &str) -> bool {
        self.tombstones.read().contains(key)
    }

    /// Records the outcome of an L2 delete for one key, tombstoning it on failure.
    ///
    /// The tombstone is cleared only by a successful `delete` or a successful
    /// `set` for that key — i.e. exactly when the stale L2 value is known to be
    /// gone or overwritten. See the `tombstones` field docs for why there is no
    /// TTL.
    ///
    /// `pub(crate)` so the tombstone regression test can drive the exact
    /// failure this exists for without needing a Redis instance that accepts
    /// writes and then rejects deletes.
    pub(crate) fn record_delete_outcome(&self, key: &str, outcome: Result<(), CacheError>) {
        match outcome {
            Ok(()) => {
                self.tombstones.write().remove(key);
                self.note_cache_operation(key, "delete", "success");
            }
            Err(e) => {
                self.note_cache_operation(key, "delete", "error");
                ::tracing::warn!(
                    target: "cache",
                    cache_key = %key,
                    error = %e,
                    "Failed to delete cache entry from Redis; tombstoning key until a fresh write"
                );
                self.tombstones.write().insert(key.to_owned());
            }
        }
    }

    /// Batch-delete multiple keys. Clears L1 for each, fires a single
    /// Redis `DEL k1 k2 k3 ...` pipeline, and broadcasts one
    /// `InvalidationType::Key` per key (跨实例失效语义保持不变).
    ///
    /// Use when invalidating many keys at once (sliding sync 连接断开时
    /// 清空 1 prefix + 4 精确 key). 把 N 次 RTT 折成 1 次 RTT.
    pub async fn delete_batch(&self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        for key in keys {
            self.local.remove(key);
        }
        if let Some(redis) = &self.redis {
            match redis.delete_batch(keys).await {
                Ok(()) => {
                    let mut tombstones = self.tombstones.write();
                    for key in keys {
                        tombstones.remove(key);
                    }
                }
                Err(e) => {
                    ::tracing::warn!(
                        target: "cache",
                        count = keys.len(),
                        error = %e,
                        "Failed to batch-delete cache entries from Redis; tombstoning keys until a fresh write"
                    );
                    // One pipeline failure leaves *every* key's L2 entry in
                    // place, so every key gets a tombstone.
                    let mut tombstones = self.tombstones.write();
                    for key in keys {
                        tombstones.insert(key.clone());
                    }
                }
            }
        } else {
            let mut tombstones = self.tombstones.write();
            for key in keys {
                tombstones.remove(key);
            }
        }
        for key in keys {
            if let Err(e) = self.broadcast_invalidation(key, InvalidationType::Key).await {
                tracing::warn!("Failed to broadcast key invalidation: {}", e);
            }
        }
    }

    /// Deletes a key and broadcasts a cross-instance invalidation.
    pub async fn delete_with_invalidation(&self, key: &str, invalidation_type: InvalidationType) {
        match invalidation_type {
            InvalidationType::Key => {
                self.local.remove(key);
                if let Some(redis) = &self.redis {
                    self.record_delete_outcome(key, redis.delete(key).await);
                }
            }
            InvalidationType::Pattern | InvalidationType::Prefix => {
                self.invalidate_local_pattern(key);
                // I-11: L2 must go too. `get` backfills L1 from Redis on an L1
                // miss, so leaving the L2 entry behind re-populated the cache
                // with the very snapshot the caller asked to drop — for the
                // whole TTL window, on every Redis-backed deployment.
                if let Some(redis) = &self.redis {
                    let glob = invalidation_glob(key, invalidation_type);
                    if let Err(e) = redis.delete_by_pattern(&glob).await {
                        // Not tombstoned: a tombstone is keyed on an exact key,
                        // and the failed scan never told us which keys matched.
                        // The entries expire with their own TTL, but this must
                        // never disappear silently.
                        ::tracing::warn!(
                            target: "cache",
                            pattern = %key,
                            glob = %glob,
                            error = %e,
                            "Failed to purge cache entries from Redis by pattern; stale L2 entries remain until their TTL"
                        );
                    }
                }
            }
            InvalidationType::All => {
                self.local.cache.invalidate_all();
                // D-2: 同时清空所有命名空间缓存
                for ns in self.local.namespaces.values() {
                    ns.cache.invalidate_all();
                    ns.deadlines.write().clear();
                }
            }
        }
        if let Err(e) = self.broadcast_invalidation(key, invalidation_type).await {
            tracing::warn!("Failed to broadcast invalidation: {}", e);
        }
    }

    /// Records one cache operation into `cache_operations_total`.
    ///
    /// `cache_type` is the key's namespace prefix (`room_state:…` →
    /// `room_state`), which is what the Grafana hit-rate panel groups by; keys
    /// without a namespace report `other`. `backend` says whether L2 (Redis)
    /// was in play. Best-effort by construction: with no global metrics handle
    /// installed (unit tests, tools) this is a no-op, and it never fails a
    /// cache call.
    ///
    /// Scope: the single-key `get`/`get_checked`/`set`/`set_checked`/`delete`
    /// paths. The batch variants (`get_batch`/`delete_batch`) issue one
    /// operation per *call*, not per key, so they are intentionally not
    /// counted here — the panel's ratio stays meaningful, its totals are a
    /// lower bound for batch-heavy workloads.
    fn note_cache_operation(&self, key: &str, operation: &str, result: &str) {
        let Some(metrics) = synapse_common::server_metrics::global_server_metrics() else {
            return;
        };
        let cache_type = key.split(':').next().filter(|prefix| !prefix.is_empty()).unwrap_or("other");
        metrics.record_cache_operation_labeled(
            cache_type,
            if self.use_redis { "redis" } else { "memory" },
            operation,
            result,
        );
    }

    /// Retrieves and deserializes a value, falling back to L2 (Redis) on L1 miss.
    /// Returns `Ok(None)` for cache miss; returns `Err` only on serialization or
    /// non-recoverable backend failure.
    pub async fn get<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Result<Option<T>, ApiError> {
        let key = key.to_string();

        // L1: Local Cache
        if let Some(val) = self.local.get_raw(&key) {
            if let Ok(result) = serde_json::from_str(&val) {
                self.note_cache_operation(&key, "get", "hit");
                return Ok(Some(result));
            }
        }

        // L2: Redis Cache — a tombstoned key means the last L2 delete failed,
        // so the entry still in Redis is the one the caller asked to drop.
        if self.use_redis && !self.is_tombstoned(&key) {
            if let Some(redis) = &self.redis {
                if let Some((val, remaining_ttl)) = redis.get_with_ttl(&key).await {
                    if let Ok(result) = serde_json::from_str(&val) {
                        // Populate L1 with the *remaining* L2 lifetime, never a
                        // fresh builder-TTL window (see `set` for why).
                        self.backfill_l1(&key, &val, remaining_ttl);
                        self.note_cache_operation(&key, "get", "hit");
                        return Ok(Some(result));
                    }
                }
            }
        }
        self.note_cache_operation(&key, "get", "miss");
        Ok(None)
    }

    /// Like [`get`](Self::get) but propagates Redis errors instead of treating
    /// them as a cache miss. Security-critical callers (e.g. account lockout)
    /// must fail closed on Redis outage rather than silently bypassing the lock.
    pub async fn get_checked<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Result<Option<T>, ApiError> {
        let key = key.to_string();

        // L1: Local Cache
        if let Some(val) = self.local.get_raw(&key) {
            if let Ok(result) = serde_json::from_str(&val) {
                self.note_cache_operation(&key, "get", "hit");
                return Ok(Some(result));
            }
        }

        // L2: Redis Cache — propagate errors (fail closed). A tombstoned key
        // means the last L2 delete failed, so the entry still in Redis is the
        // one the caller asked to drop; report a miss instead of reading it.
        if self.use_redis && !self.is_tombstoned(&key) {
            if let Some(redis) = &self.redis {
                let val = match redis.get_checked_with_ttl(&key).await {
                    Ok(val) => val,
                    Err(e) => {
                        self.note_cache_operation(&key, "get", "error");
                        return Err(ApiError::internal_with_cause("Redis GET failed", e));
                    }
                };
                if let Some((val, remaining_ttl)) = val {
                    if let Ok(result) = serde_json::from_str(&val) {
                        // Populate L1 with the remaining L2 lifetime.
                        self.backfill_l1(&key, &val, remaining_ttl);
                        self.note_cache_operation(&key, "get", "hit");
                        return Ok(Some(result));
                    }
                }
            }
        }
        self.note_cache_operation(&key, "get", "miss");
        Ok(None)
    }

    /// Batch fetch multiple keys from the cache (L1 local + L2 Redis MGET).
    ///
    /// Returns a `Vec<Option<T>>` with the same length as `keys`; missing keys
    /// are `None`. When Redis is enabled, all L1-missing keys are fetched via a
    /// single MGET round-trip, eliminating N+1 cache queries. When Redis is
    /// disabled, L1 is checked for each key centrally.
    pub async fn get_batch<T: for<'de> Deserialize<'de>>(&self, keys: &[String]) -> Result<Vec<Option<T>>, ApiError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }

        let mut results: Vec<Option<T>> = Vec::with_capacity(keys.len());
        let mut missing_indices: Vec<usize> = Vec::new();
        let mut missing_keys: Vec<String> = Vec::new();

        // L1: Local Cache - check all keys first
        for (i, key) in keys.iter().enumerate() {
            if let Some(val) = self.local.get_raw(key) {
                if let Ok(result) = serde_json::from_str::<T>(&val) {
                    results.push(Some(result));
                    continue;
                }
            }
            results.push(None);
            // Tombstoned keys must not reach the MGET below: the stale L2
            // entry is still there, so fetching it would undo the delete.
            if self.is_tombstoned(key) {
                continue;
            }
            missing_indices.push(i);
            missing_keys.push(key.clone());
        }

        if missing_keys.is_empty() {
            return Ok(results);
        }

        // L2: Redis Cache - batch fetch missing keys via MGET
        if self.use_redis {
            if let Some(redis) = &self.redis {
                let raw_values = redis.get_batch_with_ttl(&missing_keys).await;
                for (idx, raw) in raw_values.into_iter().enumerate() {
                    let result_index = missing_indices[idx];
                    if let Some((val, remaining_ttl)) = raw {
                        if let Ok(result) = serde_json::from_str::<T>(&val) {
                            // Populate L1 with the remaining L2 lifetime.
                            self.backfill_l1(&missing_keys[idx], &val, remaining_ttl);
                            results[result_index] = Some(result);
                        }
                    }
                }
            }
        }

        Ok(results)
    }

    /// Best-effort cache write: Redis write failures are swallowed (fail-open),
    /// which is safe for pure-cache data whose authority is the database — a
    /// failed write only means the next read misses and falls back to DB.
    /// Security-critical callers must use [`set_checked`](Self::set_checked).
    pub async fn set<T: Serialize>(&self, key: &str, value: T, ttl: u64) -> Result<(), ApiError> {
        if let Ok(val) = serde_json::to_string(&value) {
            // P1: honour the per-write `ttl` for the local tier too. Previously
            // this called `local.set_raw`, which ignores `ttl` and falls back to
            // the builder-wide `CacheConfig::time_to_live`; callers that pass a
            // short TTL (or a lockout window such as 900s) silently got a
            // different L1 lifetime than they asked for.
            self.local_write(key, &val, ttl);
            if self.use_redis {
                if let Some(redis) = &self.redis {
                    // Best-effort L2 write (fail-open, see the doc comment):
                    // the failure is still *counted* so the
                    // `cache_operations_total{backend="redis",result="error"}`
                    // alert has data even though the call itself succeeds.
                    if let Err(e) = redis.set(key, &val, ttl).await {
                        self.note_cache_operation(key, "set", "error");
                        ::tracing::debug!(target: "cache", cache_key = %key, error = %e, "Best-effort Redis SET failed");
                        // Keep any tombstone: the stale L2 entry was not
                        // overwritten, so it must stay unreadable.
                    } else {
                        self.tombstones.write().remove(key);
                        self.note_cache_operation(key, "set", "success");
                    }
                }
            } else {
                self.tombstones.write().remove(key);
                self.note_cache_operation(key, "set", "success");
            }
        } else {
            self.note_cache_operation(key, "set", "error");
        }
        Ok(())
    }

    /// Like [`set`](Self::set) but propagates Redis errors instead of silently
    /// swallowing them. Security-critical callers (e.g. account lockout) must
    /// fail closed on Redis outage rather than leaving the lock unset.
    pub async fn set_checked(&self, key: &str, value: &str, ttl: u64) -> Result<(), ApiError> {
        // P1: same per-write TTL guarantee as `set`.
        self.local_write(key, value, ttl);
        if self.use_redis {
            if let Some(redis) = &self.redis {
                if let Err(e) = redis.set(key, value, ttl).await {
                    self.note_cache_operation(key, "set", "error");
                    return Err(ApiError::internal_with_cause("Redis SET failed", e));
                }
            }
        }
        // L2 now holds the fresh value (or is not in use), so any tombstone
        // recorded by a failed delete has served its purpose.
        self.tombstones.write().remove(key);
        self.note_cache_operation(key, "set", "success");
        Ok(())
    }

    /// Writes `value` into L1 with the caller's TTL, mirroring L2 semantics.
    ///
    /// `ttl == 0` means "no expiry" on the Redis side (`SET` without `EX`), so
    /// the L1 builder TTL is used instead of an immediate deadline — treating 0
    /// as "expire now" would make the L1 entry vanish while L2 kept it forever.
    fn local_write(&self, key: &str, value: &str, ttl: u64) {
        if ttl == 0 {
            self.local.set_raw(key, value);
        } else {
            self.local.set_raw_with_ttl(key, value, Duration::from_secs(ttl));
        }
    }

    /// Populates L1 from an L2 read, carrying the L2 entry's **remaining**
    /// lifetime rather than starting a fresh builder-TTL window.
    ///
    /// `remaining_ttl` is `None` when the Redis key has no expiry; the L1
    /// builder TTL is then the closest available approximation.
    fn backfill_l1(&self, key: &str, value: &str, remaining_ttl: Option<u64>) {
        match remaining_ttl {
            Some(ms) => self.local.set_raw_with_ttl(key, value, Duration::from_millis(ms.max(1))),
            None => self.local.set_raw(key, value),
        }
    }

    /// Atomically increments a counter whose TTL is installed **only when the
    /// key is created**, returning the new value.
    ///
    /// `record_login_failure` used to do `get` → `set(ttl)` on every attempt,
    /// which restarts the window each time. Read together with the L1
    /// builder-TTL bug in [`set`](Self::set) that produced the observed
    /// "permanent lock": the advertised 300 s window could last 2 h in L1, and
    /// a steady attacker could hold it open indefinitely on both tiers.
    ///
    /// With a fixed window the counter always decays: the window opens on the
    /// first failure and is never extended, so the lock lifts on its own even
    /// under sustained attack. Redis is authoritative when configured (it must
    /// be, for cross-instance consistency); the shared count is mirrored into
    /// L1 with the *same* remaining TTL so a following `get` cannot outlive it.
    pub async fn increment_counter(&self, key: &str, ttl: u64) -> u64 {
        if self.use_redis {
            if let Some(redis) = &self.redis {
                match redis.increment_with_ttl(key, ttl).await {
                    Ok((count, remaining_ms)) => {
                        self.local.set_raw_with_ttl(
                            key,
                            &count.to_string(),
                            Duration::from_millis(remaining_ms.max(1)),
                        );
                        return count;
                    }
                    Err(e) => {
                        ::tracing::warn!(
                            target: "cache",
                            cache_key = %key,
                            error = %e,
                            "Redis INCR failed; this failure was counted locally only"
                        );
                    }
                }
            }
        }
        self.local.increment_counter(key, Duration::from_secs(ttl))
    }

    /// Try to acquire a distributed lock (Redis SET NX EX).
    ///
    /// Returns `Ok(true)` if acquired; `Ok(false)` if already held by another
    /// process. Returns `Err` if Redis is unavailable (caller should decide
    /// whether to fail-open or fail-closed).
    pub async fn try_acquire_lock(&self, lock_key: &str, ttl_secs: u64) -> Result<bool, ApiError> {
        if self.use_redis {
            if let Some(redis) = &self.redis {
                redis
                    .set_nx(lock_key, "locked", ttl_secs)
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Redis SETNX failed", e))
            } else {
                Err(ApiError::internal("Redis not available"))
            }
        } else {
            // No Redis: fail-open (let the DB's UNIQUE constraint protect idempotency)
            Ok(true)
        }
    }

    /// Release a distributed lock (best-effort, errors swallowed).
    ///
    /// Lock auto-expires via TTL if the holder crashes, so failures are safe.
    pub async fn release_lock(&self, lock_key: &str) {
        if self.use_redis {
            if let Some(redis) = &self.redis {
                redis.delete_lock(lock_key).await;
            }
        }
    }

    /// C-3: Batch set multiple key-value pairs with a single Redis pipeline.
    ///
    /// Eliminates N+1 cache writes: presence batch updates, room member
    /// batch caching, etc. can now populate L1 + L2 in O(1) Redis round-trip
    /// instead of O(N) individual SET calls.
    ///
    /// Each tuple is `(key, serialized_value, ttl)`. Values must already be
    /// serialized by the caller (typically via `serde_json::to_string`).
    pub async fn set_batch_serialized(&self, entries: &[(String, String, u64)]) -> Result<(), ApiError> {
        if entries.is_empty() {
            return Ok(());
        }
        // L1: set all local entries synchronously
        for (key, value, ttl) in entries {
            // P1: per-entry TTL, not the builder default — batch callers
            // (presence, member lists) pass short TTLs on purpose.
            self.local_write(key, value, *ttl);
        }
        // L2: single Redis pipeline round-trip
        if self.use_redis {
            if let Some(redis) = &self.redis {
                ignore_write_failure(redis.set_batch(entries).await, "L2 batch cache write");
            }
        }
        Ok(())
    }

    /// C-3: Batch set multiple typed values with a single Redis pipeline.
    ///
    /// Convenience wrapper that serializes each value before calling
    /// `set_batch_serialized`.
    pub async fn set_batch<T: Serialize>(&self, entries: &[(String, T, u64)]) -> Result<(), ApiError> {
        if entries.is_empty() {
            return Ok(());
        }
        let serialized: Vec<(String, String, u64)> = entries
            .iter()
            .filter_map(|(key, value, ttl)| serde_json::to_string(value).ok().map(|v| (key.clone(), v, *ttl)))
            .collect();
        self.set_batch_serialized(&serialized).await
    }

    /// Get a value from the cache, or fetch and cache it on miss with single-flight protection.
    ///
    /// This prevents cache stampede when a hot key expires: only one fetch
    /// operation runs for a given key, while concurrent requests wait for it to
    /// complete and then reuse the cached result. On a cache miss the caller
    /// supplied `fetch` closure is invoked; its result is written back to both
    /// L1 (local) and L2 (Redis) caches with the provided `ttl` before being
    /// returned. If the `fetch` fails the error is propagated and nothing is
    /// cached, so the next request will retry.
    pub async fn get_or_fetch<F, Fut, T>(&self, key: &str, ttl: u64, fetch: F) -> Result<T, ApiError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<T, ApiError>>,
        T: serde::Serialize + serde::de::DeserializeOwned + Clone,
    {
        // Fast path: value already cached.
        if let Some(cached) = self.get::<T>(key).await? {
            return Ok(cached);
        }

        // Single-flight: get or create a per-key mutex so only one fetch runs.
        let mutex = {
            let mut in_flight = self.in_flight.lock().await;
            in_flight.entry(key.to_string()).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone()
        };

        // 持有单飞锁执行 fetch；结果（含 Err）在锁释放后统一清理，避免 in_flight
        // 只插不删导致 map 无限增长（#31）。
        let result = {
            let _guard = mutex.lock().await;

            let fetched: Result<T, ApiError> = async {
                // Double-check after acquiring the lock: another request may have
                // already populated the cache while we were waiting.
                if let Some(cached) = self.get::<T>(key).await? {
                    return Ok(cached);
                }

                // Cache miss confirmed under the guard — fetch, cache, and return.
                let value = fetch().await?;
                self.set(key, &value, ttl).await?;
                Ok(value)
            }
            .await;

            fetched
        };

        // 锁已释放（_guard drop），清理单飞条目，防止 map 无限增长。
        self.in_flight.lock().await.remove(key);
        result
    }

    /// Set negative cache for "not found" results to prevent repeated lookups
    pub async fn set_not_found(&self, key: &str, ttl: u64) -> Result<(), ApiError> {
        let marker = "NOT_FOUND";
        // P1: same per-write TTL guarantee as `set` — a negative entry must not
        // outlive the TTL the caller asked for (the L1 builder default is 2 h).
        self.local_write(key, marker, ttl);
        if self.use_redis {
            if let Some(redis) = &self.redis {
                ignore_write_failure(redis.set(key, marker, ttl).await, "L2 negative-cache write");
            }
        }
        Ok(())
    }

    /// Check if a key was cached as "not found"
    pub async fn is_not_found(&self, key: &str) -> bool {
        // Check L1
        if let Some(val) = self.local.get_raw(key) {
            if val == "NOT_FOUND" {
                return true;
            }
        }
        // Check L2
        if self.use_redis {
            if let Some(redis) = &self.redis {
                if let Some(val) = redis.get(key).await {
                    if val == "NOT_FOUND" {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Increments a hash field by `delta`. Used for token-bucket rate limiting.
    pub async fn hincrby(&self, key: &str, field: &str, delta: i64) -> Result<i64, ApiError> {
        if self.use_redis {
            if let Some(redis) = &self.redis {
                return redis
                    .hincrby(key, field, delta)
                    .await
                    .map_err(|e| ApiError::internal_with_cause("Redis error", e));
            }
        }
        Ok(0) // Local cache doesn't support HINCRBY yet, just return 0 or implement later
    }

    /// Returns all fields and values of a Redis hash.
    pub async fn hgetall(&self, key: &str) -> Result<HashMap<String, String>, ApiError> {
        if self.use_redis {
            if let Some(redis) = &self.redis {
                return redis.hgetall(key).await.map_err(|e| ApiError::internal_with_cause("Redis error", e));
            }
        }
        Ok(HashMap::new())
    }

    /// Sets or extends the TTL of an existing key.
    pub async fn expire(&self, key: &str, ttl: u64) {
        if self.use_redis {
            if let Some(redis) = &self.redis {
                redis.expire(key, ttl).await;
            }
        }
    }

    /// Returns `true` when the cache manager has a working Redis backend.
    ///
    /// This is used by the rate-limit layer to decide whether token-bucket
    /// state is shared across workers (Redis) or process-local (in-memory).
    pub fn is_redis_enabled(&self) -> bool {
        self.use_redis
    }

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

        let _ = self.rate_limit_local.entry_by_ref(key).and_compute_with(|existing| {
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
        });

        Ok(decision.get())
    }
}

/// Translates an invalidation pattern into the Redis glob that matches the same
/// keys in L2.
///
/// Keys are stored verbatim in both tiers (no namespace prefix is added by the
/// Redis backend), so the mapping mirrors [`CacheManager::invalidate_local_pattern`]:
/// a `Prefix` invalidation is a trailing-`*` glob, and a `Pattern` without `*`
/// uses the same "contains" semantics, expressed as `*<key>*`.
fn invalidation_glob(key: &str, invalidation_type: InvalidationType) -> String {
    match invalidation_type {
        InvalidationType::Prefix => format!("{key}*"),
        _ if key.contains('*') => key.to_owned(),
        _ => format!("*{key}*"),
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
struct LocalRateLimitState {
    tokens: f64,
    last_ms: u64,
}

/// 审查 #6：本地限流桶（Redis 不可用时的降级路径）的容量与 TTL 上限。
/// 此前用无界 `HashMap`，攻击者用随机 IP/账号即可让桶无限增长导致 OOM。
/// 改用带容量 + TTL 的 moka cache 自动驱逐。
const RATE_LIMIT_LOCAL_MAX_ENTRIES: u64 = 100_000;
const RATE_LIMIT_LOCAL_TTL_SECS: u64 = 300;

fn new_rate_limit_local_cache() -> moka::sync::Cache<String, LocalRateLimitState> {
    moka::sync::Cache::builder()
        .max_capacity(RATE_LIMIT_LOCAL_MAX_ENTRIES)
        .time_to_live(std::time::Duration::from_secs(RATE_LIMIT_LOCAL_TTL_SECS))
        .build()
}

#[cfg(test)]
mod tombstone_capacity_tests {
    use super::{Tombstones, MAX_TOMBSTONES};

    /// INF-04：墓碑集合必须有上限，且超限时淘汰最旧（FIFO）项，避免 Redis 长期
    /// 故障时无界增长导致 OOM。
    #[test]
    fn tombstones_are_capped_and_evict_oldest_first() {
        let mut tombstones = Tombstones::new();
        for i in 0..(MAX_TOMBSTONES + 250) {
            tombstones.insert(format!("key-{i}"));
        }
        assert_eq!(tombstones.order.len(), MAX_TOMBSTONES, "插入顺序队列不得超过上限");
        assert!(!tombstones.contains("key-0"), "最早的墓碑应被淘汰");
        assert!(tombstones.contains(&format!("key-{}", MAX_TOMBSTONES + 249)), "最新的墓碑必须保留");
    }

    #[test]
    fn removing_a_tombstone_frees_it_for_reinsertion() {
        let mut tombstones = Tombstones::new();
        tombstones.insert("k".to_string());
        assert!(tombstones.contains("k"));
        tombstones.remove("k");
        assert!(!tombstones.contains("k"));
        tombstones.insert("k".to_string());
        assert!(tombstones.contains("k"));
    }
}
