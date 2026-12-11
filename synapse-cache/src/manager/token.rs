//! JWT 令牌缓存与用户在线标记：L1 + L2 双层读写与撤销广播。

use synapse_common::claims::Claims;

use super::CacheManager;
use crate::best_effort::ignore_write_failure;
use crate::invalidation::InvalidationType;

impl CacheManager {
    /// Retrieves and validates a JWT from the cache. Returns `None` if absent or expired.
    pub async fn get_token(&self, token: &str) -> Option<Claims> {
        if let Some(claims) = self.local.get(token) {
            if claims.exp >= chrono::Utc::now().timestamp() {
                return Some(claims);
            }
            self.local.remove(token);
            return None;
        }

        if self.use_redis {
            if let Some(redis) = &self.redis {
                if let Some(val) = redis.get(token).await {
                    if let Ok(claims) = serde_json::from_str::<Claims>(&val) {
                        if claims.exp >= chrono::Utc::now().timestamp() {
                            self.local.set(token, &claims);
                            return Some(claims);
                        }
                        // 过期令牌清理失败需可观测（BE-10）；留一条过期记录本身无害。
                        if let Err(e) = redis.delete(token).await {
                            tracing::warn!(target: "cache", error = %e, "L2 expired token cleanup failed");
                        }
                        return None;
                    }
                }
            }
        }
        None
    }

    /// Caches a JWT with the given TTL in both L1 and L2.
    pub async fn set_token(&self, token: &str, claims: &Claims, ttl: u64) {
        // Update L1
        self.local.set(token, claims);
        // Update L2
        if self.use_redis {
            if let Some(redis) = &self.redis {
                if let Ok(val) = serde_json::to_string(claims) {
                    ignore_write_failure(redis.set(token, &val, ttl).await, "L2 token cache write");
                }
            }
        }
    }

    /// Revokes a JWT from all cache layers and broadcasts invalidation.
    pub async fn delete_token(&self, token: &str) {
        self.local.remove(token);
        if let Some(redis) = &self.redis {
            // 安全相关：令牌撤销（登出/刷新轮换/吊销）。Redis 删除失败不能再静默
            // 吞掉——被撤销的令牌若残留在跨实例缓存中，其它实例仍可能命中并接受，
            // 构成 fail-open（与 #13 登录锁定 fail-closed 原则一致，改为显式记录）。
            if let Err(e) = redis.delete(token).await {
                ::tracing::error!(target: "cache", error = %e, "Failed to delete revoked token from Redis cache");
            }
        }
        if let Err(e) = self.broadcast_invalidation(token, InvalidationType::Key).await {
            tracing::warn!("Failed to broadcast token invalidation: {}", e);
        }
    }

    /// Returns `Some(true/false)` if the user active flag is cached, `None` if not present.
    pub async fn is_user_active(&self, user_id: &str) -> Option<bool> {
        let key = format!("user:active:{user_id}");
        self.get::<bool>(&key).await.ok().flatten()
    }

    /// Caches the user-active flag (`active`) with the given TTL.
    pub async fn set_user_active(&self, user_id: &str, active: bool, ttl: u64) {
        let key = format!("user:active:{user_id}");
        if let Err(e) = self.set(&key, active, ttl).await {
            ::tracing::error!(target: "cache", "Failed to set user active status: {}", e);
        }
    }
}
