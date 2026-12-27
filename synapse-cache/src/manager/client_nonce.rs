//! TJG-Client-Proof v1 的 nonce 防重放占用。
//!
//! 有 Redis 时走单条 `SET NX PX`（跨实例原子）；无 Redis 时退回进程内表，
//! 单实例部署仍具备防重放能力。

use std::time::{Duration, Instant};

use super::CacheManager;

const LOCAL_NONCE_MAX_ENTRIES: usize = 100_000;

/// Proof nonce 占用结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonceClaim {
    /// 首次出现并已占用。
    Claimed,
    /// 已存在（重放）。
    Replayed,
    /// 在 fail-closed 模式下共享存储不可用。
    Unavailable,
}

impl CacheManager {
    /// 尝试占用一个 Proof nonce；`true` 表示首次出现，`false` 表示重放。
    ///
    /// 兼容旧调用：Redis 写入失败时记录告警并退回本地表。
    pub async fn claim_client_proof_nonce(&self, key: &str, ttl: Duration) -> bool {
        self.claim_client_proof_nonce_strict(key, ttl, false).await == NonceClaim::Claimed
    }

    /// 尝试占用一个 Proof nonce；`fail_closed=true` 时共享 Redis 写入失败返回 `Unavailable`
    /// 而不是退回单进程内存表，避免多实例部署下重放窗口。
    pub async fn claim_client_proof_nonce_strict(&self, key: &str, ttl: Duration, fail_closed: bool) -> NonceClaim {
        if let Some(redis) = &self.redis {
            match redis.set_nx_px(key, "1", ttl.as_millis() as u64).await {
                Ok(true) => return NonceClaim::Claimed,
                Ok(false) => return NonceClaim::Replayed,
                Err(error) if fail_closed => {
                    tracing::error!(%error, "client proof nonce Redis SET NX PX failed; failing closed");
                    return NonceClaim::Unavailable;
                }
                Err(error) => {
                    tracing::warn!(%error, "client proof nonce Redis SET NX PX failed; falling back to local table");
                }
            }
        }

        let now = Instant::now();
        let mut table = self.client_nonces_local.lock();
        if table.len() >= LOCAL_NONCE_MAX_ENTRIES {
            table.retain(|_, expires_at| *expires_at > now);
        }
        match table.get(key) {
            Some(expires_at) if *expires_at > now => NonceClaim::Replayed,
            _ => {
                table.insert(key.to_string(), now + ttl);
                NonceClaim::Claimed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CacheConfig;
    use synapse_common::config::{CircuitBreakerConfig, RedisConfig};

    fn unreachable_redis_config() -> RedisConfig {
        RedisConfig {
            host: "127.0.0.1".to_string(),
            port: 1,
            username: None,
            password: None,
            key_prefix: "test:".to_string(),
            pool_size: 1,
            enabled: true,
            connection_timeout_ms: 200,
            command_timeout_ms: 200,
            circuit_breaker: CircuitBreakerConfig::default(),
        }
    }

    #[tokio::test]
    async fn redis_failure_fails_closed_when_requested() {
        let manager = CacheManager::with_redis(&unreachable_redis_config(), &CacheConfig::default())
            .expect("pool construction must not require a live server");
        assert_eq!(
            manager.claim_client_proof_nonce_strict("nonce:strict", Duration::from_secs(30), true).await,
            NonceClaim::Unavailable
        );
        assert!(
            !manager.client_nonces_local.lock().contains_key("nonce:strict"),
            "fail-closed must not write the local fallback table"
        );
    }

    #[tokio::test]
    async fn redis_failure_falls_back_to_local_table_in_audit_mode() {
        let manager = CacheManager::with_redis(&unreachable_redis_config(), &CacheConfig::default())
            .expect("pool construction must not require a live server");
        assert_eq!(
            manager.claim_client_proof_nonce_strict("nonce:audit", Duration::from_secs(30), false).await,
            NonceClaim::Claimed
        );
        assert_eq!(
            manager.claim_client_proof_nonce_strict("nonce:audit", Duration::from_secs(30), false).await,
            NonceClaim::Replayed
        );
    }

    #[tokio::test]
    async fn local_table_claims_once_when_redis_is_disabled() {
        let manager = CacheManager::new(&CacheConfig::default());
        assert_eq!(
            manager.claim_client_proof_nonce_strict("nonce:local", Duration::from_secs(30), true).await,
            NonceClaim::Claimed
        );
        assert_eq!(
            manager.claim_client_proof_nonce_strict("nonce:local", Duration::from_secs(30), true).await,
            NonceClaim::Replayed
        );
        assert_eq!(
            manager.claim_client_proof_nonce_strict("nonce:other", Duration::from_secs(30), true).await,
            NonceClaim::Claimed
        );
    }
}
