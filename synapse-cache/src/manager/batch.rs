//! 批量写入、single-flight 回源与负缓存（not-found 标记）。

use serde::Serialize;
use std::sync::Arc;

use synapse_common::ApiError;

use super::CacheManager;
use crate::best_effort::ignore_write_failure;

impl CacheManager {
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
}
