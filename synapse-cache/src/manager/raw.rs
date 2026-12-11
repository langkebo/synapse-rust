//! 原始字符串读写、单键/批量删除，以及删除失败的墓碑记账。

use std::time::Duration;

use super::CacheManager;
use crate::error::CacheError;
use crate::invalidation::InvalidationType;

impl CacheManager {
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
    pub(super) fn is_tombstoned(&self, key: &str) -> bool {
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
