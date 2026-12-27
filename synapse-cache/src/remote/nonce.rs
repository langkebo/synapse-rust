//! TJG-Client-Proof v1 nonce 占用的 Redis 原语。

use crate::error::CacheError;

use super::RedisCache;

impl RedisCache {
    /// TJG-Client-Proof v1: 单条 `SET key value NX PX ttl_ms` 原子占用 nonce。
    pub async fn set_nx_px(&self, key: &str, value: &str, ttl_ms: u64) -> Result<bool, CacheError> {
        self.with_circuit_breaker("SET NX PX", |mut conn| async move {
            let mut cmd = redis::cmd("SET");
            cmd.arg(key).arg(value).arg("NX").arg("PX").arg(ttl_ms);
            let result: Option<String> =
                cmd.query_async(&mut conn).await.map_err(|e| CacheError::OperationFailed(e.to_string()))?;
            Ok(result.is_some())
        })
        .await
    }
}
