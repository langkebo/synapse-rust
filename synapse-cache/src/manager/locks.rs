//! 基于 Redis SET NX EX 的分布式锁。

use synapse_common::ApiError;

use super::CacheManager;

impl CacheManager {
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
}
