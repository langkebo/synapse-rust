//! TJG-Client-Proof v1 的 nonce 防重放占用。
//!
//! 有 Redis 时走单条 `SET NX PX`（跨实例原子）；无 Redis 时退回进程内表，
//! 单实例部署仍具备防重放能力。

use std::time::{Duration, Instant};

use super::CacheManager;

const LOCAL_NONCE_MAX_ENTRIES: usize = 100_000;

impl CacheManager {
    /// 尝试占用一个 Proof nonce；`true` 表示首次出现，`false` 表示重放。
    ///
    /// Redis 写入失败时记录告警并退回本地表，避免因缓存故障把全部客户端拒之门外。
    pub async fn claim_client_proof_nonce(&self, key: &str, ttl: Duration) -> bool {
        if let Some(redis) = &self.redis {
            match redis.set_nx_px(key, "1", ttl.as_millis() as u64).await {
                Ok(claimed) => return claimed,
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
            Some(expires_at) if *expires_at > now => false,
            _ => {
                table.insert(key.to_string(), now + ttl);
                true
            }
        }
    }
}
