//! `CacheManager` 构造函数：本地模式与三种 Redis 接入方式。

use deadpool_redis::Pool;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use super::rate_limit::new_rate_limit_local_cache;
use super::tombstones::Tombstones;
use super::CacheManager;
use crate::error::CacheConfig;
use crate::invalidation::{
    CacheInvalidationConfig, CacheInvalidationManager, CACHE_INVALIDATION_CHANNEL, DEFAULT_LOCAL_CACHE_TTL_SECS,
    DEFAULT_REDIS_CACHE_TTL_SECS,
};
use crate::local::LocalCache;
use crate::remote::RedisCache;

impl CacheManager {
    /// Constructs a [`CacheManager`] that operates in local-only mode (no Redis).
    pub fn new(config: &CacheConfig) -> Self {
        Self {
            local: LocalCache::new(config),
            redis: None,
            use_redis: false,
            rate_limit_local: Arc::new(new_rate_limit_local_cache()),
            client_nonces_local: Arc::new(parking_lot::Mutex::new(HashMap::new())),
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
                    client_nonces_local: Arc::new(parking_lot::Mutex::new(HashMap::new())),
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
            client_nonces_local: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            invalidation_manager: Some(invalidation_manager),
            local_cache_ttl: Duration::from_secs(DEFAULT_LOCAL_CACHE_TTL_SECS),
            in_flight: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            rate_limit_metrics: OnceLock::new(),
            circuit_breaker_metrics_attached: OnceLock::new(),
            tombstones: Arc::new(parking_lot::RwLock::new(Tombstones::new())),
        }
    }
}
