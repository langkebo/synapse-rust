/// B-3：好友「拉黑」判定（单向），供邀请门禁与好友请求/建 DM 共用。
pub mod blocked_relation;
/// Domain error types for friend room.
pub mod error;
/// The `groups` module.
pub mod groups;
/// The `models` module.
pub mod models;
/// The `sharding` module.
pub mod sharding;
/// Membership-moderation mirroring hook implementation.
mod sync;
use self::models::{
    ensure_room_in_direct_map, get_room_direct_users, merge_direct_links, remove_room_from_direct_map, sort_letter_for,
    FriendListSortCacheV6,
};
pub use error::FriendRoomError;
pub use models::{
    decode_friend_list_cursor, encode_friend_list_cursor, DirectMapUpdateAction, DirectRoomSnapshot, DmPartnerInfo,
    EnsureDirectRoomResult, FriendListCursor, FriendListEntry, FriendListPage, FriendListRequest, FriendListSortCache,
    FriendRoomCreateRoomConfig, FriendRoomService, FriendRoomServiceConfig,
};
use synapse_common::{current_timestamp_millis, generate_event_id, ApiError};

use futures::future::try_join_all;
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;
use synapse_common::traits::FriendRoomProvider;
use synapse_federation::edu::EduType;
use synapse_federation::friend::FriendFederationClient;
use synapse_federation::KeyRotationManager;
use synapse_storage::CreateEventParams;

/// 阅后即焚跨服准入（B18）使用的友谊证明 state event 类型。
///
/// 证明以**本人**身份写入（`state_key == sender == user_id`），`content.peer`
/// 指向另一名房间成员；两份互相指向的证明构成「互加好友」的联邦可复制证据。
pub const FRIENDSHIP_PROOF_EVENT_TYPE: &str = "com.hula.friendship";

/// 好友证明的最长有效期（30 天）。
///
/// B20：证明此前是永久有效的——解除好友后旧状态事件仍在，跨服准入会继续
/// 认这两个人为好友。现在读写两侧都以本常量判定新鲜度：读取侧拒绝过期
/// 证明，写入侧在重新打开 DM 时刷新过期证明。
pub const FRIENDSHIP_PROOF_MAX_AGE_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

/// 判定证明是否仍在有效期内；时钟偏差向后放宽 5 分钟。
pub(crate) fn is_fresh_friendship_proof(certified_at: Option<i64>, now_ms: i64) -> bool {
    const CLOCK_SKEW_MS: i64 = 5 * 60 * 1_000;
    certified_at.is_some_and(|ts| ts >= now_ms - FRIENDSHIP_PROOF_MAX_AGE_MS && ts <= now_ms + CLOCK_SKEW_MS)
}

const FRIEND_LIST_CACHE_TTL_SECS: u64 = 300;
const FRIEND_ROOM_ID_CACHE_TTL_SECS: u64 = 3600;
/// W5 热路径调优：shard 快照缓存 5s，避免 get_friends_page 必读 DB。
/// 写路径主动 delete 确保 strong consistency（写后读最新）。
const FRIEND_LIST_SNAPSHOT_TTL_SECS: u64 = 5;

// W6 优化：sort cache 使用 v6 key-value 结构
// - key: friends:list:v6:sort:{user_id}:{room_id}:{sort_by}
// - value: FriendListSortCacheV6（内嵌 fingerprint，写入自然失效旧 value）
// 这样 Redis key 不随写入次数膨胀。

// W5 sharding helper：把 fan-out 读取到的所有 shard content 合并成单一 Value。
///
/// 输入：fan-out 顺序的 `(state_key, content)` 列表（按 state_key 字典序）。
/// 输出：聚合后的 `{ "friends": [...], "version": N }`，其中：
/// - `friends[]` 拼接所有 shard 的 `friends` 数组（按字典序，避免分页边界跳变）
/// - `version` 取各 shard `version` 字段的 max —— 语义"任一 shard 变过 = 整体变过"
///
/// 兼容：当 `shards` 为空时返回默认空 content（与 v4 unwrap_or 行为一致）。
// Standalone helper functions for friend list operations.
pub mod friend_list;

use self::friend_list::*;

impl FriendRoomService {
    /// See [`new_with_dependencies`].
    pub fn new(config: FriendRoomServiceConfig, key_rotation_manager: Arc<KeyRotationManager>) -> Self {
        let federation_client =
            Arc::new(FriendFederationClient::new(config.server_name.clone(), Some(key_rotation_manager)));
        Self::new_with_dependencies(config, federation_client)
    }

    /// See [`new_with_dependencies`].
    pub fn new_with_dependencies(
        config: FriendRoomServiceConfig,
        federation_client: Arc<FriendFederationClient>,
    ) -> Self {
        Self {
            friend_storage: config.friend_storage,
            room_service: config.room_service,
            user_storage: config.user_storage,
            presence_storage: config.presence_storage,
            account_data_storage: config.account_data_storage,
            cache: config.cache,
            retention_storage: config.retention_storage,
            server_name: config.server_name,
            federation_client,
        }
    }

    /// 创建或获取好友列表房间
    ///
    /// Uses a Redis SETNX distributed lock to prevent two concurrent requests
    /// from both passing the DB-miss check and calling `create_room()` twice.
    /// The lock key is `friend_room_lock:{user_id}` with a 5-second TTL so a
    /// crashed holder's lock auto-expires.
    ///
    /// If Redis is unavailable the lock is skipped (fail-open) — the DB's
    /// unique constraint on `m.direct` still protects against duplicate rows.
    pub async fn create_friend_list_room(&self, user_id: &str) -> Result<String, FriendRoomError> {
        // Fast path: check Redis cache first
        let room_cache_key = format!("friends:room_id:{}", user_id);
        if let Ok(Some(room_id)) = self.cache.get::<String>(&room_cache_key).await {
            return Ok(room_id);
        }

        // Check DB（数据库错误不能当成"没有房间"继续建，否则会重复创建）
        if let Some(room_id) = self.friend_storage.get_friend_list_room_id(user_id).await? {
            drop(self.cache.set(&room_cache_key, room_id.clone(), FRIEND_ROOM_ID_CACHE_TTL_SECS).await);
            return Ok(room_id);
        }

        // ── Race window: two requests can both see DB miss and call create_room().
        //    Protect it with a distributed lock.
        let lock_key = format!("friend_room_lock:{}", user_id);
        let lock_ttl = 5; // seconds

        let acquired = match self.cache.try_acquire_lock(&lock_key, lock_ttl).await {
            Ok(acquired) => acquired,
            Err(e) => {
                // Redis down — fail-open; DB unique constraint is the safety net
                tracing::warn!(user_id = %user_id, error = %e,
                    "Redis lock unavailable, proceeding without distributed lock");
                true
            }
        };

        if !acquired {
            // Another request is creating this room. Wait with exponential
            // backoff (20/40/80/160ms, capped by the 500ms budget) so a typical
            // sub-20ms creation returns immediately, while a slow holder costs
            // ~4 DB lookups instead of 25 fixed 20ms polls (BE-15).
            const INITIAL_POLL_MS: u64 = 20;
            const MAX_WAIT_MS: u64 = 500;
            let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_millis(MAX_WAIT_MS);
            let mut delay_ms = INITIAL_POLL_MS;

            loop {
                let remaining = deadline.checked_duration_since(tokio::time::Instant::now()).unwrap_or_default();
                if remaining.is_zero() {
                    tracing::warn!(user_id = %user_id,
                        "Lock holder timed out, proceeding to create room");
                    break;
                }
                tokio::time::sleep(remaining.min(tokio::time::Duration::from_millis(delay_ms))).await;

                // Re-check cache
                if let Ok(Some(room_id)) = self.cache.get::<String>(&room_cache_key).await {
                    return Ok(room_id);
                }
                // Re-check DB (room may have been created by the holder)
                if let Some(room_id) = self.friend_storage.get_friend_list_room_id(user_id).await? {
                    drop(self.cache.set(&room_cache_key, room_id.clone(), FRIEND_ROOM_ID_CACHE_TTL_SECS).await);
                    return Ok(room_id);
                }
                delay_ms = delay_ms.saturating_mul(2).min(MAX_WAIT_MS);
            }
        }

        // ── Lock acquired (or we decided to proceed after Redis failure) ──
        // Double-check DB inside lock in case the holder just finished
        if let Some(room_id) = self.friend_storage.get_friend_list_room_id(user_id).await? {
            let _ = self.cache.release_lock(&lock_key).await;
            drop(self.cache.set(&room_cache_key, room_id.clone(), FRIEND_ROOM_ID_CACHE_TTL_SECS).await);
            return Ok(room_id);
        }

        tracing::debug!(user_id = %user_id, "Acquired friend-room lock, creating room");

        let config = FriendRoomCreateRoomConfig {
            name: Some("Friends".to_string()),
            visibility: Some("private".to_string()),
            preset: Some("private_chat".to_string()),
            topic: Some("User Friends List".to_string()),
            room_type: Some("m.friends".to_string()),
            ..Default::default()
        };

        // 关键区统一收口：create_room / 写 state 任一步失败都会以 `?` 提前返回，
        // 必须在返回前释放锁，否则锁要等 5s TTL 才过期，期间并发请求只能轮询。
        let result = async {
            let response = self.room_service.lifecycle().create_room(user_id, config.into()).await?;
            let room_id = response
                .get("room_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ApiError::internal("Failed to get room_id from create_room response"))?
                .to_string();

            let content = json!({ "friends": [], "version": 1 });
            if let Err(e) = self.send_state_event(&room_id, user_id, "m.friends.list", "", content).await {
                // 补偿：create_room 已提交，但 m.friends.list 未写成 ⇒ 留下「有房无状态」的半截数据。
                // get_friend_list_room_id 依据 m.room.create 事件判定房间存在，重试会直接命中该空房，
                // 所以必须撤销刚创建的房间，让下一次请求重新走完整创建流程。
                if let Err(cleanup_err) = self.room_service.state().delete_room(&room_id, user_id).await {
                    tracing::error!(
                        user_id = %user_id,
                        room_id = %room_id,
                        error = %cleanup_err,
                        "好友列表房间状态写入失败后补偿删房也失败，房间可能残留为空状态"
                    );
                } else {
                    tracing::warn!(
                        user_id = %user_id,
                        room_id = %room_id,
                        error = %e,
                        "好友列表房间状态写入失败，已撤销刚创建的房间"
                    );
                }
                return Err(e);
            }

            // Cache the newly created room_id
            drop(self.cache.set(&room_cache_key, room_id.clone(), FRIEND_ROOM_ID_CACHE_TTL_SECS).await);

            Ok::<String, FriendRoomError>(room_id)
        }
        .await;

        // 无论成功还是失败都释放锁（等价 finally）。
        self.cache.release_lock(&lock_key).await;

        if let Err(e) = &result {
            tracing::warn!(user_id = %user_id, error = %e,
                "Friend room creation failed; lock released for retry");
        }

        let room_id = result?;

        tracing::debug!(user_id = %user_id, room_id = %room_id, "Friend room created successfully");
        Ok(room_id)
    }
}

mod direct_rooms;
mod inbound;
mod membership;
mod page;
mod requests;

#[async_trait::async_trait]
impl FriendRoomProvider for FriendRoomService {
    async fn handle_incoming_friend_request(
        &self,
        user_id: &str,
        requester_id: &str,
        content: serde_json::Value,
    ) -> Result<(), ApiError> {
        self.handle_incoming_friend_request(user_id, requester_id, content).await.map_err(|e| {
            // Convert FriendRoomError to ApiError via From impl
            ApiError::from(e)
        })
    }

    async fn handle_incoming_friend_accept(
        &self,
        requester_id: &str,
        accepter_id: &str,
        room_id: &str,
    ) -> Result<(), ApiError> {
        self.handle_incoming_friend_accept(requester_id, accepter_id, room_id).await.map_err(ApiError::from)
    }
}

#[cfg(test)]
mod tests;
