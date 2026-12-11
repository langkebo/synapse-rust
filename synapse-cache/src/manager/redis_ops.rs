//! Redis 哈希 / TTL 直通操作。

use std::collections::HashMap;

use synapse_common::ApiError;

use super::CacheManager;

impl CacheManager {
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
}
