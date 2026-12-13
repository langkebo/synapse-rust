//! MSC4195 —— LiveKit 参与登记表：记下「谁拿过本机签发的 token」，好在成员离开时摘除。
//!
//! ## 为什么需要这张表
//!
//! `get_token` 下发的 JWT 里 `roomJoin` 一旦生效，连接就握在客户端手里；homeserver
//! 之后**再也无法用矩阵侧的事件反查出 SFU 上的 connection**：`participant identity`
//! 是 `Base64(SHA256([user_id, member_id]))` 的单向哈希（见
//! `synapse_common::livekit_jwt::livekit_participant_identity`），room name 同样只是
//! `slot_id` 的哈希。要移除某个人的连接，唯一的办法是**签发时就记下**这些值。
//!
//! 登记表只覆盖**本机签发**的 token，这恰好就是本机能负责的全部：联邦
//! `get_token` 在本仓恒 400（不代签、不指向别人的 SFU），所以远端成员的连接
//! 不在本表里，也不该由本机去踢。
//!
//! ## 按用户索引
//!
//! 清理的触发点是**某个具体成员**的 `m.room.member` 变成 `leave` / `ban`，只能摘掉
//! 这个人的连接 —— 同房间其他人的通话必须继续。所以表是
//! `room_id → user_id → Vec<Participation>`：一个人可能有多个 `member_id`（多设备、
//! 多个 slot），离开时全部摘掉。
//!
//! ## 两层存储
//!
//! - **L1**：进程内 `HashMap`。签发的进程与处理 `leave` 的进程通常相同，命中就不碰 Redis。
//! - **L2**：`CacheManager`（Redis），键 `rtc:livekit:participants:{room_id}`，
//!   值为上面那个 JSON，TTL 取这一批里最大的 `exp`。
//!
//! 多 worker 部署下 token 由 A 进程签发、`leave` 落到 B 进程，只有 L2 能救；
//! 未配缓存（`cache: None`）时退化为纯 L1，同一条代码路径不需要分支。
//!
//! **不存 `api_key` / `api_secret`**：凭据在移除时按 `api_base` 重新解析
//! （[`crate::rtc::RtcInfraService::transport_for_api_base`]），把密钥写进 Redis
//! 是纯粹的泄漏面。

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use synapse_cache::CacheManager;

/// Redis 键前缀（房间 ID 直接拼接在后面）。
const KEY_PREFIX: &str = "rtc:livekit:participants:";

/// `room_id → user_id → 该用户在本房间的参与记录`。
type RoomEntries = HashMap<String, Vec<Participation>>;

/// 一次 token 签发留下的记录 —— 足以在需要时把这条连接从 SFU 上摘掉。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participation {
    /// SFU 的 HTTP API 基址（`resolve_api_base` 的结果），移除时按它选回凭据。
    pub api_base: String,
    /// LiveKit room name（`slot_id` 的哈希）。
    pub room_name: String,
    /// LiveKit participant identity（`[user_id, member_id]` 的哈希）。
    pub identity: String,
    /// token 过期时间（**秒**，与 JWT `exp` 一致）。过期后连接必然已断，
    /// 条目没有用处，只是缓存里的垃圾。
    pub exp: i64,
}

impl Participation {
    /// 是否指向 SFU 上的同一个连接。
    fn same_target(&self, other: &Self) -> bool {
        self.api_base == other.api_base && self.room_name == other.room_name && self.identity == other.identity
    }
}

/// 参与登记表。
pub struct LivekitParticipationTracker {
    /// `None` ⇒ 纯 L1（单测与未配 Redis 的部署）。
    cache: Option<Arc<CacheManager>>,
    /// `room_id → user_id → 记录`。
    local: Mutex<HashMap<String, RoomEntries>>,
}

impl LivekitParticipationTracker {
    /// 构造。`cache` 为 `None` 时只写内存。
    pub fn new(cache: Option<Arc<CacheManager>>) -> Self {
        Self { cache, local: Mutex::new(HashMap::new()) }
    }

    /// 登记一次签发。`exp` 已过的记录直接丢弃 —— 那条 token 已经无效了。
    ///
    /// 同一 `(api_base, room_name, identity)` 只保留一条：客户端会周期性刷新
    /// token，如果每次追加，一次长通话就能把这张表撑到无界。
    pub async fn track(&self, room_id: &str, user_id: &str, participation: Participation) {
        let now = now_secs();
        if participation.exp <= now {
            return;
        }
        {
            let mut guard = self.local.lock().await;
            let entries = guard.entry(room_id.to_string()).or_default().entry(user_id.to_string()).or_default();
            merge(entries, participation, now);
        }
        self.publish(room_id).await;
    }

    /// 取走**某个用户**在某房间的全部登记（取走即删）。
    ///
    /// 只取这个人的：同房间其他人的连接必须保留。结果可能来自 L1、L2 或两者的并集
    /// —— L2 的写入是「读-改-写」，两个进程并发签发时一侧可能没看见另一侧，只有
    /// 取并集才不漏；重复项按目标去重，所以并集不会让同一个连接被摘两次。
    ///
    /// 缓存读失败时退回 L1：清理是尽力而为的收尾，不能因为 Redis 抖动让已经提交的
    /// `leave` 变成失败。
    pub async fn take_user(&self, room_id: &str, user_id: &str) -> Vec<Participation> {
        let now = now_secs();
        let local = {
            let mut guard = self.local.lock().await;
            let taken = guard.get_mut(room_id).and_then(|users| users.remove(user_id)).unwrap_or_default();
            if guard.get(room_id).is_some_and(RoomEntries::is_empty) {
                guard.remove(room_id);
            }
            taken
        };

        let Some(cache) = &self.cache else {
            return prune(local, now);
        };

        let key = room_key(room_id);
        let mut remote = cache.get::<RoomEntries>(&key).await.ok().flatten().unwrap_or_default();
        let remote_taken = remote.remove(user_id).unwrap_or_default();
        if remote.is_empty() {
            cache.delete(&key).await;
        } else if let Err(error) = cache.set(&key, &remote, ttl_for(&remote, now)).await {
            ::tracing::warn!(
                room_id = %room_id,
                error = %error,
                "Failed to rewrite the LiveKit participation registry after taking entries"
            );
        }

        union(local, remote_taken, now)
    }

    /// 这个房间是否有待清理的登记（签发过 token 且还没取走）。
    ///
    /// 离开路径的前置闸门：绝大多数 `m.room.member` 离开事件与 RTC 无关（没打过
    /// 电话的房间、远端成员），闸门让它们**一次数据库读都不做**。
    /// 缓存故障时返回 `false`：此时 `take_user` 也只能看到 L1，而 Redis 故障期间
    /// 让每一次 `leave` 都多读一次事件表不值得。
    pub async fn tracks_room(&self, room_id: &str) -> bool {
        if self.local.lock().await.get(room_id).is_some_and(|users| !users.is_empty()) {
            return true;
        }
        let Some(cache) = &self.cache else {
            return false;
        };
        match cache.get::<RoomEntries>(&room_key(room_id)).await {
            Ok(Some(users)) => !users.is_empty(),
            Ok(None) => false,
            Err(error) => {
                ::tracing::warn!(
                    room_id = %room_id,
                    error = %error,
                    "Failed to read the LiveKit participation registry; skipping SFU cleanup"
                );
                false
            }
        }
    }

    /// 本进程内某房间（或某人）的登记条数 —— 测试与排障用。
    #[cfg(test)]
    pub async fn local_len(&self, room_id: &str, user_id: &str) -> usize {
        self.local.lock().await.get(room_id).and_then(|users| users.get(user_id)).map_or(0, Vec::len)
    }

    /// 把本进程对该房间的登记写穿到 L2。
    ///
    /// 读-改-写而不是直接覆盖：L2 里可能还有别的进程写入的条目，覆盖会把它们丢掉，
    /// 那些连接就再也清理不掉了。并发窗口内丢失的是「另一侧刚写的一条」，会被下一次
    /// `track` / `take_user` 的并集兜住。
    async fn publish(&self, room_id: &str) {
        let Some(cache) = &self.cache else {
            return;
        };
        let now = now_secs();
        let local = self.local.lock().await.get(room_id).cloned().unwrap_or_default();
        if local.is_empty() {
            return;
        }

        let key = room_key(room_id);
        let mut merged = cache.get::<RoomEntries>(&key).await.ok().flatten().unwrap_or_default();
        for (user_id, entries) in &local {
            let target = merged.entry(user_id.clone()).or_default();
            for entry in entries {
                merge(target, entry.clone(), now);
            }
        }
        prune_users(&mut merged, now);

        if let Err(error) = cache.set(&key, &merged, ttl_for(&merged, now)).await {
            // 不影响已经签发的 token：L1 仍在，单进程路径照样能清理。
            ::tracing::warn!(
                room_id = %room_id,
                error = %error,
                "Failed to persist the LiveKit participation registry"
            );
        }
    }
}

impl std::fmt::Debug for LivekitParticipationTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LivekitParticipationTracker").field("has_cache", &self.cache.is_some()).finish_non_exhaustive()
    }
}

/// `room_id` → Redis 键。
fn room_key(room_id: &str) -> String {
    format!("{KEY_PREFIX}{room_id}")
}

/// 插入并保持「同一连接只留最新一条」「过期条目即时清掉」这两条不变量。
fn merge(entries: &mut Vec<Participation>, participation: Participation, now: i64) {
    entries.retain(|existing| existing.exp > now && !existing.same_target(&participation));
    entries.push(participation);
}

/// 只保留仍然有效的条目。
fn prune(entries: Vec<Participation>, now: i64) -> Vec<Participation> {
    entries.into_iter().filter(|entry| entry.exp > now).collect()
}

/// 清掉过期条目，并丢弃因此变空的用户。
fn prune_users(users: &mut RoomEntries, now: i64) {
    users.retain(|_, entries| {
        entries.retain(|entry| entry.exp > now);
        !entries.is_empty()
    });
}

/// L1 与 L2 的并集，按目标去重。
fn union(local: Vec<Participation>, remote: Vec<Participation>, now: i64) -> Vec<Participation> {
    let mut all = prune(local, now);
    for entry in prune(remote, now) {
        if !all.iter().any(|existing| existing.same_target(&entry)) {
            all.push(entry);
        }
    }
    all
}

/// 这一批登记对应的缓存寿命：最晚过期的那条决定，且永不为 0
/// （Redis 里 TTL 0 意味着立刻过期）。
fn ttl_for(users: &RoomEntries, now: i64) -> u64 {
    users.values().flatten().map(|entry| entry.exp - now).max().unwrap_or(1).max(1) as u64
}

/// 当前 Unix 秒（与 JWT `exp` 同一刻度）。
fn now_secs() -> i64 {
    synapse_common::current_timestamp_millis() / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn participation(identity: &str, exp: i64) -> Participation {
        Participation {
            api_base: "https://lk.example.com".to_string(),
            room_name: "room-hash".to_string(),
            identity: identity.to_string(),
            exp,
        }
    }

    /// 登记后能被同一个进程取走，取走后不再重复返回。
    #[tokio::test]
    async fn track_then_take_returns_once() {
        let tracker = LivekitParticipationTracker::new(None);
        tracker.track("!r:example.com", "@alice:example.com", participation("id-1", now_secs() + 600)).await;

        assert!(tracker.tracks_room("!r:example.com").await);
        let taken = tracker.take_user("!r:example.com", "@alice:example.com").await;
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].identity, "id-1");

        assert!(tracker.take_user("!r:example.com", "@alice:example.com").await.is_empty(), "取走即删");
        assert!(!tracker.tracks_room("!r:example.com").await);
    }

    /// 同一用户反复刷新 token 只留一条，且 exp 取最新。
    #[tokio::test]
    async fn repeated_track_for_same_participant_collapses() {
        let tracker = LivekitParticipationTracker::new(None);
        tracker.track("!r:example.com", "@alice:example.com", participation("id-1", now_secs() + 60)).await;
        tracker.track("!r:example.com", "@alice:example.com", participation("id-1", now_secs() + 3600)).await;

        assert_eq!(tracker.local_len("!r:example.com", "@alice:example.com").await, 1);
        let taken = tracker.take_user("!r:example.com", "@alice:example.com").await;
        assert_eq!(taken.len(), 1);
        assert!(taken[0].exp >= now_secs() + 3600, "应保留最新一次签发");
    }

    /// 一个人离开只摘他自己的连接：同房间其他人的通话不能被误踢。
    #[tokio::test]
    async fn leaving_one_user_keeps_the_others() {
        let tracker = LivekitParticipationTracker::new(None);
        tracker.track("!r:example.com", "@alice:example.com", participation("alice-1", now_secs() + 600)).await;
        tracker.track("!r:example.com", "@bob:example.com", participation("bob-1", now_secs() + 600)).await;

        let taken = tracker.take_user("!r:example.com", "@bob:example.com").await;
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].identity, "bob-1");
        assert!(tracker.tracks_room("!r:example.com").await, "alice 的登记必须还在");
        assert_eq!(tracker.local_len("!r:example.com", "@alice:example.com").await, 1);
    }

    /// 多设备：同一个人的多个 `member_id` 在离开时全部摘掉。
    #[tokio::test]
    async fn all_devices_of_a_user_are_taken_together() {
        let tracker = LivekitParticipationTracker::new(None);
        tracker.track("!r:example.com", "@alice:example.com", participation("dev-1", now_secs() + 600)).await;
        tracker.track("!r:example.com", "@alice:example.com", participation("dev-2", now_secs() + 600)).await;

        let taken = tracker.take_user("!r:example.com", "@alice:example.com").await;
        assert_eq!(taken.len(), 2);
    }

    /// 已经过期的 token 不登记，也不会在清理时发起无效请求。
    #[tokio::test]
    async fn expired_token_is_not_tracked() {
        let tracker = LivekitParticipationTracker::new(None);
        tracker.track("!r:example.com", "@alice:example.com", participation("id-1", now_secs() - 1)).await;

        assert!(!tracker.tracks_room("!r:example.com").await);
        assert!(tracker.take_user("!r:example.com", "@alice:example.com").await.is_empty());
    }

    /// 不同房间互不影响：A 房间的离开不能摘掉 B 房间的连接。
    #[tokio::test]
    async fn rooms_are_isolated() {
        let tracker = LivekitParticipationTracker::new(None);
        tracker.track("!a:example.com", "@alice:example.com", participation("alice", now_secs() + 600)).await;
        tracker.track("!b:example.com", "@bob:example.com", participation("bob", now_secs() + 600)).await;

        let taken = tracker.take_user("!a:example.com", "@bob:example.com").await;
        assert!(taken.is_empty(), "bob 没有在 A 房间登记过");
        assert!(tracker.tracks_room("!b:example.com").await, "B 房间的登记必须还在");
    }

    /// TTL 由最晚过期的条目决定，且永不为 0。
    #[test]
    fn ttl_follows_latest_expiry() {
        let now = 1_000;
        let mut users = RoomEntries::new();
        users.insert(
            "@alice:example.com".to_string(),
            vec![participation("id-1", now + 10), participation("id-2", now + 120)],
        );
        assert_eq!(ttl_for(&users, now), 120);

        users.insert("@bob:example.com".to_string(), vec![participation("id-3", now)]);
        assert_eq!(ttl_for(&users, now), 120, "已过期的条目不能拉低 TTL");
        assert_eq!(ttl_for(&RoomEntries::new(), now), 1, "空表也不能给出 0");
    }
}
