//! Typing Service - 打字提示服务
//!
//! 该模块提供 Matrix 打字提示（Typing Indicator）管理功能。
//!
//! # 功能
//!
//! - 设置和清除用户的打字状态
//! - 获取房间中正在打字的用户列表
//! - 自动清理过期的打字状态
//!
//! # 多 Worker 一致性
//!
//! 打字状态通过 CacheManager（L1 本地 + L2 Redis）存储，确保多 worker
//! 部署时各节点共享同一份打字状态。Redis 不可用时自动降级为本地缓存。
//!
//! # 示例
//!
//! ```text
//! use synapse_services::TypingService;
//!
//! #[tokio::main]
//! async fn main() {
//!     let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
//!     let service = TypingService::new(cache);
//!
//!     // 设置用户正在打字
//!     service.set_typing("!room:example.com", "@alice:example.com", 30000).await.unwrap();
//!
//!     // 获取房间中正在打字的用户
//!     let typing_users = service.get_typing_users("!room:example.com").await.unwrap();
//!     assert!(typing_users.contains_key("@alice:example.com"));
//! }
//! ```

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use synapse_cache::CacheManager;
use synapse_common::current_timestamp_millis;
use synapse_common::ApiResult;

/// 打字用户信息
///
/// 存储用户打字状态的详细信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypingUser {
    /// 用户 ID（例如：@alice:example.com）
    pub user_id: String,
    /// 房间 ID（例如：!room:example.com）
    pub room_id: String,
    /// 打字状态超时时间（毫秒）
    pub timeout_ms: u64,
    /// 打字状态开始时间戳（毫秒）
    pub started_ts: i64,
}

/// 房间级别打字状态快照，用于 Redis 存储
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RoomTypingState {
    users: Vec<TypingUser>,
}

/// 生成房间级别打字状态缓存键
fn room_typing_key(room_id: &str) -> String {
    format!("typing:room:{room_id}")
}

/// 默认打字状态 TTL（秒）：最大超时 + 缓冲
const DEFAULT_TYPING_TTL: u64 = 120;

/// 3-R4: 房间级读改写串行化的进程内分片数（与好友分组同一模式）。
const TYPING_ROOM_LOCK_SHARDS: usize = 64;
/// 3-R4: 分布式锁 TTL（秒）；临界区只含内存/DB 读写，正常远小于该值。
const TYPING_ROOM_LOCK_TTL_SECS: u64 = 5;

/// 3-R4: 按 `room_id` 取进程内互斥分片。
fn typing_room_shard(room_id: &str) -> &'static tokio::sync::Mutex<()> {
    use std::hash::{Hash, Hasher};

    static SHARDS: std::sync::OnceLock<Vec<tokio::sync::Mutex<()>>> = std::sync::OnceLock::new();
    let shards = SHARDS.get_or_init(|| (0..TYPING_ROOM_LOCK_SHARDS).map(|_| tokio::sync::Mutex::new(())).collect());

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    room_id.hash(&mut hasher);
    &shards[(hasher.finish() as usize) % shards.len()]
}

/// The `TypingService` struct.
pub struct TypingService {
    cache: Arc<CacheManager>,
}

impl TypingService {
    /// 创建新的打字服务实例
    ///
    /// # 参数
    ///
    /// * `cache` - 缓存管理器，支持 L1 本地 + L2 Redis 双层缓存
    pub fn new(cache: Arc<CacheManager>) -> Self {
        Self { cache }
    }

    /// 3-R4: 串行化同一房间的 typing 集合「读 → 改 → 写回」。
    ///
    /// typing 状态是整份集合覆盖写，并发 PUT 会各自读到旧快照、后写者覆盖先写者。
    /// 进程内用分片互斥保证本实例串行；多实例再叠加 Redis 分布式锁。锁不可用或
    /// 被其它实例占用则降级继续（typing 是 best-effort，客户端会周期性重发），
    /// 但至少保住本实例内不会丢用户；不引入固定窗口重试，避免新的 flake 来源。
    ///
    /// 传 future 而不是闭包，使 future 在调用方作用域构造，可直接借用调用方局部变量。
    pub async fn with_room_lock<T, Fut>(&self, room_id: &str, fut: Fut) -> ApiResult<T>
    where
        Fut: std::future::Future<Output = ApiResult<T>>,
    {
        let _local = typing_room_shard(room_id).lock().await;

        let lock_key = format!("typing:room_lock:{room_id}");
        let distributed = match self.cache.try_acquire_lock(&lock_key, TYPING_ROOM_LOCK_TTL_SECS).await {
            Ok(acquired) => acquired,
            Err(e) => {
                ::tracing::warn!(room_id = %room_id, error = %e,
                    "typing room lock unavailable (Redis down); relying on in-process shard lock");
                false
            }
        };

        let result = fut.await;

        if distributed {
            self.cache.release_lock(&lock_key).await;
        }
        result
    }

    /// See [`set_typing`].
    pub async fn set_typing(&self, room_id: &str, user_id: &str, timeout_ms: u64) -> ApiResult<()> {
        let key = room_typing_key(room_id);

        let typing_user = TypingUser {
            user_id: user_id.to_string(),
            room_id: room_id.to_string(),
            timeout_ms,
            started_ts: current_timestamp_millis(),
        };

        // 读取当前房间的打字状态，更新或添加用户
        let mut state: RoomTypingState = self
            .cache
            .get::<RoomTypingState>(&key)
            .await
            .unwrap_or_default()
            .unwrap_or(RoomTypingState { users: Vec::new() });

        // 移除同一用户的旧状态（如果存在）
        state.users.retain(|u| u.user_id != user_id);
        state.users.push(typing_user);

        // 使用较长的 TTL 确保打字状态不会过早过期
        let ttl = DEFAULT_TYPING_TTL;
        self.cache.set(&key, &state, ttl).await?;

        Ok(())
    }

    /// See [`clear_typing`].
    pub async fn clear_typing(&self, room_id: &str, user_id: &str) -> ApiResult<()> {
        let key = room_typing_key(room_id);

        let mut state: RoomTypingState = match self.cache.get::<RoomTypingState>(&key).await {
            Ok(Some(s)) => s,
            _ => return Ok(()),
        };

        state.users.retain(|u| u.user_id != user_id);

        if state.users.is_empty() {
            self.cache.delete(&key).await;
        } else {
            let ttl = DEFAULT_TYPING_TTL;
            self.cache.set(&key, &state, ttl).await?;
        }

        Ok(())
    }

    /// See [`get_typing_users`].
    pub async fn get_typing_users(&self, room_id: &str) -> ApiResult<HashMap<String, u64>> {
        let now = current_timestamp_millis();
        let key = room_typing_key(room_id);

        let mut state: RoomTypingState = match self.cache.get::<RoomTypingState>(&key).await {
            Ok(Some(s)) => s,
            _ => return Ok(HashMap::new()),
        };

        // 清除过期用户
        let original_len = state.users.len();
        state.users.retain(|u| {
            let expiry = u.started_ts + (u.timeout_ms as i64);
            expiry > now
        });

        let result: HashMap<String, u64> = state.users.iter().map(|u| (u.user_id.clone(), u.timeout_ms)).collect();

        // 如果清除了过期用户，更新缓存
        if state.users.len() != original_len {
            if state.users.is_empty() {
                self.cache.delete(&key).await;
            } else {
                let ttl = DEFAULT_TYPING_TTL;
                if let Err(e) = self.cache.set(&key, &state, ttl).await {
                    ::tracing::warn!(room_id = %room_id, cache_key = %key, error = %e, "Failed to refresh typing cache");
                }
            }
        }

        Ok(result)
    }

    /// See [`get_typing_users_batch`].
    pub async fn get_typing_users_batch(&self, room_ids: &[String]) -> ApiResult<HashMap<String, Vec<String>>> {
        let now = current_timestamp_millis();
        let mut result: HashMap<String, Vec<String>> = HashMap::with_capacity(room_ids.len());

        for room_id in room_ids {
            result.insert(room_id.clone(), Vec::new());

            let key = room_typing_key(room_id);
            if let Ok(Some(mut state)) = self.cache.get::<RoomTypingState>(&key).await {
                let original_len = state.users.len();
                state.users.retain(|u| {
                    let expiry = u.started_ts + (u.timeout_ms as i64);
                    expiry > now
                });

                let user_ids: Vec<String> = state.users.iter().map(|u| u.user_id.clone()).collect();
                result.insert(room_id.clone(), user_ids);

                if state.users.len() != original_len {
                    if state.users.is_empty() {
                        self.cache.delete(&key).await;
                    } else {
                        let ttl = DEFAULT_TYPING_TTL;
                        if let Err(e) = self.cache.set(&key, &state, ttl).await {
                            ::tracing::warn!(
                                room_id = %room_id,
                                cache_key = %key,
                                error = %e,
                                "Failed to refresh typing cache in batch lookup"
                            );
                        }
                    }
                }
            }
        }

        Ok(result)
    }

    /// See [`get_user_typing`].
    pub async fn get_user_typing(&self, room_id: &str, user_id: &str) -> ApiResult<Option<u64>> {
        let now = current_timestamp_millis();
        let key = room_typing_key(room_id);

        let state: RoomTypingState = match self.cache.get::<RoomTypingState>(&key).await {
            Ok(Some(s)) => s,
            _ => return Ok(None),
        };

        for user in &state.users {
            if user.user_id == user_id {
                let expiry = user.started_ts + (user.timeout_ms as i64);
                if expiry > now {
                    return Ok(Some(user.timeout_ms));
                }
            }
        }

        Ok(None)
    }

    /// See [`clear_expired_typing`].
    pub fn clear_expired_typing(&self) -> ApiResult<()> {
        // 在 Redis 模式下，过期条目由 TTL 自动清理。
        // 此方法保留用于兼容性，实际清理发生在 get_typing_users 读取时。
        Ok(())
    }
}

impl Default for TypingService {
    fn default() -> Self {
        // 无 Redis 的默认实例，仅用于测试
        Self { cache: Arc::new(CacheManager::new(&synapse_cache::CacheConfig::default())) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synapse_cache::CacheConfig;

    fn create_test_service() -> TypingService {
        let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
        TypingService::new(cache)
    }

    #[tokio::test]
    async fn test_set_typing() {
        let service = create_test_service();

        service.set_typing("!room:example.com", "@user:example.com", 30000).await.unwrap();

        let timeout = service.get_user_typing("!room:example.com", "@user:example.com").await.unwrap();
        assert!(timeout.is_some());
        assert_eq!(timeout, Some(30000));
    }

    #[tokio::test]
    async fn test_clear_typing() {
        let service = create_test_service();

        service.set_typing("!room:example.com", "@user:example.com", 30000).await.unwrap();
        service.clear_typing("!room:example.com", "@user:example.com").await.unwrap();

        let timeout = service.get_user_typing("!room:example.com", "@user:example.com").await.unwrap();
        assert!(timeout.is_none());
    }

    #[tokio::test]
    async fn test_get_typing_users() {
        let service = create_test_service();

        service.set_typing("!room:example.com", "@user1:example.com", 30000).await.unwrap();
        service.set_typing("!room:example.com", "@user2:example.com", 30000).await.unwrap();

        let users = service.get_typing_users("!room:example.com").await.unwrap();

        assert_eq!(users.len(), 2);
        assert!(users.contains_key("@user1:example.com"));
        assert!(users.contains_key("@user2:example.com"));
    }

    #[tokio::test]
    async fn test_get_user_not_typing() {
        let service = create_test_service();

        let timeout = service.get_user_typing("!room:example.com", "@user:example.com").await.unwrap();
        assert!(timeout.is_none());
    }

    #[tokio::test]
    async fn test_typing_different_rooms() {
        let service = create_test_service();

        service.set_typing("!room1:example.com", "@user:example.com", 30000).await.unwrap();
        service.set_typing("!room2:example.com", "@user:example.com", 30000).await.unwrap();

        let users1 = service.get_typing_users("!room1:example.com").await.unwrap();
        let users2 = service.get_typing_users("!room2:example.com").await.unwrap();

        assert!(users1.contains_key("@user:example.com"));
        assert!(users2.contains_key("@user:example.com"));
    }

    #[tokio::test]
    async fn test_clear_expired_typing() {
        let service = create_test_service();

        // Set typing with 0 timeout (immediately expired)
        service.set_typing("!room:example.com", "@user:example.com", 0).await.unwrap();

        // Clear expired
        service.clear_expired_typing().unwrap();

        // Expired users are cleaned up on read in get_typing_users
        let timeout = service.get_user_typing("!room:example.com", "@user:example.com").await.unwrap();
        assert!(timeout.is_none());
    }

    #[tokio::test]
    async fn test_typing_timeout() {
        let service = create_test_service();

        service.set_typing("!room:example.com", "@user:example.com", 5000).await.unwrap();

        let timeout = service.get_user_typing("!room:example.com", "@user:example.com").await.unwrap();
        assert_eq!(timeout, Some(5000));
    }

    /// 3-R4: 并发用户在同一房间调用 `set_typing` 时，房间锁必须让每次读改写
    /// 串行执行，最终集合包含全部用户（无锁时后写者会覆盖先写者）。
    #[tokio::test]
    async fn concurrent_set_typing_under_room_lock_keeps_all_users() {
        let service = Arc::new(create_test_service());
        let room = "!concurrent:example.com";
        let mut tasks = Vec::new();
        for i in 0..32 {
            let service = service.clone();
            tasks.push(tokio::spawn(async move {
                let user_id = format!("@u{i}:example.com");
                service
                    .with_room_lock(room, async { service.set_typing(room, &user_id, 30_000).await })
                    .await
                    .expect("set typing under room lock");
            }));
        }
        for task in tasks {
            task.await.expect("task must not panic");
        }

        let users = service.get_typing_users(room).await.expect("typing users");
        assert_eq!(users.len(), 32, "all concurrent typers must survive the read-modify-write: {users:?}");
    }

    #[tokio::test]
    async fn test_overwrite_typing() {
        let service = create_test_service();

        service.set_typing("!room:example.com", "@user:example.com", 30000).await.unwrap();
        service.set_typing("!room:example.com", "@user:example.com", 60_000).await.unwrap();

        let timeout = service.get_user_typing("!room:example.com", "@user:example.com").await.unwrap();
        assert_eq!(timeout, Some(60_000));
    }
}
