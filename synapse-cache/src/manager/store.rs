//! 类型化读写（反序列化 / 序列化）与 L1 回填、TTL 对齐。

use serde::{Deserialize, Serialize};
use std::time::Duration;

use synapse_common::ApiError;

use super::CacheManager;

impl CacheManager {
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

    /// Writes `value` into L1 with the caller's TTL, mirroring L2 semantics.
    ///
    /// `ttl == 0` means "no expiry" on the Redis side (`SET` without `EX`), so
    /// the L1 builder TTL is used instead of an immediate deadline — treating 0
    /// as "expire now" would make the L1 entry vanish while L2 kept it forever.
    pub(super) fn local_write(&self, key: &str, value: &str, ttl: u64) {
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
    pub(super) fn backfill_l1(&self, key: &str, value: &str, remaining_ttl: Option<u64>) {
        match remaining_ttl {
            Some(ms) => self.local.set_raw_with_ttl(key, value, Duration::from_millis(ms.max(1))),
            None => self.local.set_raw(key, value),
        }
    }
}
