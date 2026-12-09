//! 共享计数器（登录锁定、UIA 口令锁定用它记失败次数）。
//!
//! 启用 Redis 时以 Redis 为准，读写都不经过进程内 L1，后端错误上抛给调用方
//! 裁决 fail-open / fail-closed。从 `manager.rs` 拆出：文件大小棘轮要求
//! 受保护文件只减不增。

use std::time::Duration;

use synapse_common::ApiError;

use super::CacheManager;

impl CacheManager {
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
    /// under sustained attack.
    ///
    /// Redis-authoritative when Redis is configured: the shared count is the
    /// result, and a backend failure is returned as `Err` so the caller owns
    /// the fail-open / fail-closed decision. It used to fall back to counting
    /// in L1 only, which gives every instance its own budget and multiplies
    /// the lockout threshold by the instance count during a Redis outage. The
    /// count is deliberately **not** mirrored into L1 — see
    /// [`get_counter`](Self::get_counter). Without Redis the local tier is the
    /// only one and stays authoritative.
    pub async fn increment_counter(&self, key: &str, ttl: u64) -> Result<u64, ApiError> {
        if self.use_redis {
            if let Some(redis) = &self.redis {
                let outcome = redis.increment_with_ttl(key, ttl).await;
                self.note_cache_operation(key, "incr", if outcome.is_ok() { "success" } else { "error" });
                return outcome.map_err(|e| ApiError::internal_with_cause("Redis INCR failed", e));
            }
        }
        Ok(self.local.increment_counter(key, Duration::from_secs(ttl)))
    }

    /// Reads a counter written by [`increment_counter`](Self::increment_counter).
    ///
    /// When Redis is configured the read goes to Redis and **never** to L1: a
    /// local copy below the threshold would let the lockout check pass without
    /// contacting the backend, turning a Redis outage into a fail-open window.
    /// A backend failure is returned as `Err` for the caller to act on.
    pub async fn get_counter(&self, key: &str) -> Result<Option<u64>, ApiError> {
        let parse = |raw: String| {
            raw.parse::<u64>().map_err(|e| ApiError::internal_with_cause("cached counter is not a decimal integer", e))
        };
        if self.use_redis {
            if let Some(redis) = &self.redis {
                // Same tombstone rule as `get_checked`: the caller asked for this
                // entry to be dropped, so a leftover L2 value must not be read.
                if self.is_tombstoned(key) {
                    return Ok(None);
                }
                let outcome = redis.get_checked(key).await;
                self.note_cache_operation(key, "get", if outcome.is_ok() { "hit" } else { "error" });
                return outcome
                    .map_err(|e| ApiError::internal_with_cause("Redis GET failed", e))?
                    .map(parse)
                    .transpose();
            }
        }
        self.local.get_raw(key).map(parse).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CacheConfig;

    /// `increment_counter` opens the window on the first increment and never
    /// extends it.
    ///
    /// Before this, `record_login_failure` did `get` → `set(ttl)` on every attempt,
    /// so the window restarted each time and an attacker could hold a victim's
    /// account (or an egress IP) locked for as long as it kept re-attempting.
    #[tokio::test]
    #[allow(missing_docs)]
    async fn increment_counter_is_a_fixed_window() {
        use std::time::Duration;

        let manager = CacheManager::new(&CacheConfig::default());
        let ttl = 1;

        assert_eq!(manager.increment_counter("login_fail:test:fixed-window", ttl).await.unwrap(), 1);
        assert_eq!(manager.increment_counter("login_fail:test:fixed-window", ttl).await.unwrap(), 2);
        assert_eq!(manager.increment_counter("login_fail:test:fixed-window", ttl).await.unwrap(), 3);

        // A read-back through the counter path sees the same count.
        assert_eq!(manager.get_counter("login_fail:test:fixed-window").await.unwrap(), Some(3));

        // sleep-reason: 等 TTL 过期（1s 窗口）
        tokio::time::sleep(Duration::from_millis(1100)).await;

        assert_eq!(
            manager.increment_counter("login_fail:test:fixed-window", ttl).await.unwrap(),
            1,
            "the window must restart from 1 once the fixed window has elapsed"
        );
        assert_eq!(
            manager.get_counter("login_fail:test:fixed-window").await.unwrap(),
            Some(1),
            "读回的必须是与写入同一份计数"
        );
    }

    /// 构造 Redis 后端不可达的 manager（端口 1 保留，连接立即失败）。
    fn unreachable_redis_manager() -> CacheManager {
        use deadpool_redis::{Config as RedisPoolConfig, Runtime as RedisRuntime};

        const BROKEN_URL: &str = "redis://127.0.0.1:1";
        let pool = RedisPoolConfig::from_url(BROKEN_URL)
            .create_pool(Some(RedisRuntime::Tokio1))
            .expect("failed to build Redis pool for broken-backend test");
        CacheManager::with_redis_pool_and_url(pool, &CacheConfig::default(), BROKEN_URL)
    }

    /// 安全计数器（登录锁定）以 Redis 为准：`INCR` 失败必须把错误交给调用方裁决，
    /// 不得静默改成「只记在本进程」。进程内计数在多实例下每个实例各算一份，
    /// 等于把锁定阈值放大到「阈值 × 实例数」。
    #[tokio::test]
    #[allow(missing_docs)]
    async fn increment_counter_surfaces_redis_errors_instead_of_counting_locally() {
        let manager = unreachable_redis_manager();
        let key = "login_fail:test:outage";

        assert!(
            manager.increment_counter(key, 60).await.is_err(),
            "Redis 启用但 INCR 失败时必须返回 Err，而不是回退到进程内计数"
        );
        assert!(manager.local.get_raw(key).is_none(), "失败的递增不得在 L1 留下进程内计数");
    }

    /// 锁定判定用的读操作必须绕过 L1：L1 里的旧副本（低于阈值）会让一次 Redis
    /// 故障被当成「未锁定」放行，正是 fail-open 的成因。
    #[tokio::test]
    #[allow(missing_docs)]
    async fn get_counter_reads_redis_even_when_l1_holds_a_copy() {
        let manager = unreachable_redis_manager();
        let key = "login_fail:test:stale-l1";
        manager.local.set_raw(key, "2");

        // 对照：普通读路径由 L1 应答，看不到后端故障。
        assert_eq!(manager.get::<u32>(key).await.unwrap(), Some(2));

        assert!(manager.get_counter(key).await.is_err(), "Redis 启用时计数器读必须以 Redis 为准，后端故障要暴露成 Err");
    }
}
