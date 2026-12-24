use futures::stream::{self, StreamExt};
use std::collections::HashSet;

use super::*;

/// Result of one reconcile pass.
///
/// `succeeded` is false when any storage step failed: callers must then skip
/// recording the throttle marker so the next request retries immediately.
pub(super) struct ReconcileOutcome {
    pub(super) newly_materialized: HashSet<String>,
    pub(super) succeeded: bool,
}

impl SlidingSyncService {
    /// Build the connection tracker key from (user_id, device_id, conn_id).
    pub(super) fn connection_tracker_key(user_id: &str, device_id: &str, conn_id: Option<&str>) -> String {
        match conn_id {
            Some(cid) => format!("{user_id}:{device_id}:{cid}"),
            None => format!("{user_id}:{device_id}:"),
        }
    }

    /// B6: reconcile the materialised room set with the user's current
    /// membership, on every sync.
    ///
    /// Two kinds of drift are repaired:
    ///
    /// * rooms joined or invited since the last sync are materialised, so an
    ///   incremental sync resuming from a persisted `pos` still surfaces them
    ///   (upstream Synapse recomputes the room list per request for the same
    ///   reason — `synapse/handlers/sliding_sync/room_lists.py`);
    /// * rooms the user has left (or been kicked/banned from) are deleted, so
    ///   a stale row does not keep appearing in the list.
    ///
    /// Best-effort: a storage failure is logged and counted, and the sync
    /// continues with whatever is already materialised instead of failing the
    /// whole request. 3-R3: on failure we return an empty set but never delete
    /// rows, so the previous round's materialised rooms are preserved.
    ///
    /// Returns the room ids materialised by **this** call — rooms the
    /// connection had never seen before. `build_rooms_response` uses that set
    /// to emit `initial: true` (MSC3575) instead of keying on `pos` alone:
    /// a room joined after `pos` must be initial even on an incremental sync.
    pub(super) async fn reconcile_materialized_rooms(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> ReconcileOutcome {
        let current = match self.storage.get_membership_room_ids(user_id).await {
            Ok(ids) => ids,
            Err(error) => {
                self.increment_counter(SLIDING_SYNC_RECONCILE_FAILURES_COUNTER);
                tracing::warn!(
                    user_id = %user_id,
                    device_id = %device_id,
                    error = %error,
                    "B6: failed to load membership rooms; skipping reconcile"
                );
                return ReconcileOutcome { newly_materialized: HashSet::new(), succeeded: false };
            }
        };
        let materialized = match self.storage.get_materialized_room_ids(user_id, device_id, conn_id).await {
            Ok(ids) => ids,
            Err(error) => {
                self.increment_counter(SLIDING_SYNC_RECONCILE_FAILURES_COUNTER);
                tracing::warn!(
                    user_id = %user_id,
                    device_id = %device_id,
                    error = %error,
                    "B6: failed to load materialised rooms; skipping reconcile"
                );
                return ReconcileOutcome { newly_materialized: HashSet::new(), succeeded: false };
            }
        };
        let mut succeeded = true;

        let current: HashSet<String> = current.into_iter().collect();
        let materialized: HashSet<String> = materialized.into_iter().collect();

        // Rooms the user has left. Only explicit non-member membership rows
        // trigger removal — see `delete_departed_rooms`.
        if let Err(error) = self.storage.delete_departed_rooms(user_id, device_id, conn_id).await {
            succeeded = false;
            self.increment_counter(SLIDING_SYNC_RECONCILE_FAILURES_COUNTER);
            tracing::warn!(
                user_id = %user_id,
                device_id = %device_id,
                error = %error,
                "B6: failed to delete departed rooms"
            );
        }

        // Rooms missing from the materialised set: create their rows with the
        // same bounded parallelism the initial-sync path used.
        let missing: Vec<String> = current.difference(&materialized).cloned().collect();
        if missing.is_empty() {
            return ReconcileOutcome { newly_materialized: HashSet::new(), succeeded };
        }
        const MAX_CONCURRENT_MATERIALIZE: usize = 8;
        let results: Vec<(String, Result<_, _>)> = stream::iter(missing)
            .map(|room_id| async move {
                let result =
                    self.storage.materialize_room_from_activity(user_id, device_id, &room_id, conn_id, None).await;
                (room_id, result)
            })
            .buffer_unordered(MAX_CONCURRENT_MATERIALIZE)
            .collect()
            .await;
        let mut newly_materialized = HashSet::new();
        for (room_id, result) in results {
            match result {
                Ok(_) => {
                    newly_materialized.insert(room_id);
                }
                Err(error) => {
                    succeeded = false;
                    self.increment_counter(SLIDING_SYNC_RECONCILE_FAILURES_COUNTER);
                    tracing::warn!(
                        user_id = %user_id,
                        device_id = %device_id,
                        room_id = %room_id,
                        error = %error,
                        "B6: failed to materialise room"
                    );
                }
            }
        }
        ReconcileOutcome { newly_materialized, succeeded }
    }

    /// Returns true if any list in a sliding-sync lists response carries a
    /// non-empty `ops` array, i.e. there is new list data to deliver.
    /// Used by the idle long-poll check to decide whether a sync actually has
    /// something to return (vs. being empty and eligible for backpressure).
    pub(super) fn has_list_operations(lists: &serde_json::Value) -> bool {
        lists.as_object().is_some_and(|obj| {
            obj.values().any(|list| list.get("ops").and_then(|ops| ops.as_array()).is_some_and(|a| !a.is_empty()))
        })
    }

    /// S14: Returns true when any room in the rooms response carries a
    /// non-empty `timeline` array. Post-S14 incremental timelines only contain
    /// events newer than the client's watermark, so a non-empty timeline means
    /// genuinely new, undelivered data. Such a response must be returned
    /// immediately — parking on the notifier would never wake (the events were
    /// persisted before this request registered its waiters), and the timeout
    /// branch would drop the rooms payload while the token write-back advances
    /// the watermark past those events, permanently losing them for the client.
    pub(super) fn has_new_timeline_events(rooms: &serde_json::Value) -> bool {
        rooms.as_object().is_some_and(|obj| {
            obj.values().any(|room| {
                room.get("timeline").and_then(|timeline| timeline.as_array()).is_some_and(|a| !a.is_empty())
            })
        })
    }

    /// 判断 extensions 响应里是否有「实际新数据」，用于 is_idle 判定。
    ///
    /// to_device / e2ee / account_data / typing / receipts 每次增量 sync 都会
    /// 回显游标或空结构（如 `{"events":[],"next_batch":"..."}`、
    /// `device_one_time_keys_count` 空对象、`{"rooms":{}}`），若把它们当成
    /// 「有数据」，`extensions_response.is_none()` 永假 → is_idle 永假 → 长轮询
    /// 失效 → 客户端以网络允许的速度忙循环（实测 ~8 req/s）。因此这里只认
    /// 「真正要交付给客户端的新内容」。
    pub(super) fn has_new_extension_data(extensions: Option<&serde_json::Value>) -> bool {
        let Some(ext) = extensions else { return false };
        let Some(obj) = ext.as_object() else { return false };

        // to_device：`events` 数组非空才是有新事件（`next_batch` 游标回显不算）。
        if let Some(events) = obj.get("to_device").and_then(|td| td.get("events")).and_then(|e| e.as_array()) {
            if !events.is_empty() {
                return true;
            }
        }

        // e2ee：`device_lists.changed` / `device_lists.left` 非空才算新数据，
        // `device_one_time_keys_count` 空对象回显不算。
        if let Some(dl) = obj.get("e2ee").and_then(|e| e.get("device_lists")) {
            if dl.get("changed").and_then(|c| c.as_array()).is_some_and(|a| !a.is_empty()) {
                return true;
            }
            if dl.get("left").and_then(|l| l.as_array()).is_some_and(|a| !a.is_empty()) {
                return true;
            }
        }

        // account_data：`global` 事件数组非空 或 `rooms` 对象非空才算新数据。
        if let Some(ad) = obj.get("account_data") {
            if ad.get("global").and_then(|g| g.as_array()).is_some_and(|a| !a.is_empty()) {
                return true;
            }
            if ad.get("rooms").and_then(|r| r.as_object()).is_some_and(|o| !o.is_empty()) {
                return true;
            }
        }

        // receipts / typing：需要判断是否是「新数据」vs「回显空结构」。
        // typing：所有 rooms 的 user_ids 数组均为空 → 不算新数据。
        // receipts：已在 build_extensions_response 中做缓存去重，
        // 仅当 payload 变化时才 insert，此处检查 rooms 是否存在且非空。
        if let Some(t) = obj.get("typing") {
            if let Some(rooms) = t.get("rooms").and_then(|r| r.as_object()) {
                let has_typing = rooms.values().any(|room| {
                    room.get("content")
                        .and_then(|c| c.get("user_ids"))
                        .or_else(|| room.get("user_ids"))
                        .and_then(|u| u.as_array())
                        .is_some_and(|a| !a.is_empty())
                });
                if has_typing {
                    return true;
                }
            }
        }

        if let Some(rc) = obj.get("receipts") {
            // Receipts present with non-empty rooms means payload changed
            // (dedup in builder only inserts when changed).
            // Note: response_extensions is initialized from request extensions
            // which always contains {"enabled": true}, so just checking key
            // presence is insufficient — must check rooms content.
            if let Some(rooms) = rc.get("rooms").and_then(|r| r.as_object()) {
                if !rooms.is_empty() {
                    return true;
                }
            }
        }

        // presence：已通过变化去重（changed 才 insert），`events` 非空即新数据。
        if let Some(events) = obj.get("presence").and_then(|p| p.get("events")).and_then(|e| e.as_array()) {
            if !events.is_empty() {
                return true;
            }
        }

        // profile_updates：`users` 对象非空才算新数据。
        // 已在 build_extensions_response 中做缓存去重，相同 payload 不会插入。
        if let Some(users) = obj.get("profile_updates").and_then(|p| p.get("users")).and_then(|u| u.as_object()) {
            if !users.is_empty() {
                return true;
            }
        }

        false
    }

    /// P1-5: 检测 room_subscriptions 配置是否变化（新订阅房间、required_state 增减、
    /// timeline_limit 调整）。客户端每次 sync 都发完整的 room_subscriptions，配置一旦
    /// 变化应立即反映，而非被 is_idle 判定为空闲后超时丢弃 rooms_response（否则新订阅
    /// 的房间要等到下一个事件才出现在响应里）。用本地缓存存上一轮快照做对比。
    ///
    /// S-8: 读与写走统一缓存层。`set_raw` 异步写入 L1 + L2(Redis)，
    /// `get_raw_shared` 异步读 L1 回源 Redis 并回填 L1，二者对称。
    /// 此前用同步 `get_raw`（只读 L1）会在进程重启 / 本地驱逐 / 跨实例路由后
    /// 返回 None，误判 subscriptions_changed=true，反而令 room_subscriptions
    /// 被误包含在 rooms_response 中升级 is_idle —— 忙循环复发开关。
    pub(super) async fn room_subscriptions_changed(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        request: &SlidingSyncRequest,
    ) -> bool {
        let key = Self::subscription_snapshot_key(user_id, device_id, conn_id);
        let current = request.room_subscriptions.as_ref().map(|s| s.to_string()).unwrap_or_default();
        let changed = self.cache.get_raw_shared(&key).await.as_deref() != Some(current.as_str());
        self.cache.set_raw(&key, &current, 3600).await;
        changed
    }

    pub(super) fn subscription_snapshot_key(user_id: &str, device_id: &str, conn_id: Option<&str>) -> String {
        format!("sliding_sync:subs:{user_id}:{device_id}:{}", conn_id.unwrap_or(""))
    }

    /// Lazy GC: remove stale connection data (DB rows + cache entries) for the
    /// given user/device. A connection is considered expired when its
    /// `last_accessed_ts` is older than `CONNECTION_TTL_MS` **and** it has
    /// already been evicted from the moka TTI cache.
    ///
    /// The moka cache handles LRU eviction automatically (via `max_capacity`)
    /// and TTL expiry (via `time_to_idle`). When an entry is no longer in the
    /// tracker it means the connection has been idle beyond the TTL window, so
    /// we clean up the associated DB rows and cache keys.
    pub(super) async fn gc_expired_connections(&self, user_id: &str, device_id: &str) {
        // Retrieve all connection IDs known in the DB for this user/device.
        let lists = match self.storage.get_lists(user_id, device_id, None).await {
            Ok(lists) => lists,
            Err(e) => {
                self.increment_counter(SLIDING_SYNC_GC_FAILURES_COUNTER);
                tracing::warn!("gc_expired_connections: failed to list connections: {e}");
                return;
            }
        };

        // Collect distinct conn_ids from the DB.
        let conn_ids: std::collections::HashSet<Option<String>> = lists.into_iter().map(|l| l.conn_id).collect();

        let mut expired_count = 0u64;

        for conn_id in &conn_ids {
            let tracker_key = Self::connection_tracker_key(user_id, device_id, conn_id.as_deref());

            // If the connection is still in the tracker, it's alive — skip.
            if self.connection_tracker.get(&tracker_key).is_some() {
                continue;
            }

            // The connection is not tracked (evicted by moka TTI/LRU).
            // Check whether it has truly expired (last access older than TTL).
            // Since moka already evicted it, we know it's been idle > TTL.
            // Clean up DB rows and cache entries.
            tracing::info!(
                user_id = %user_id,
                device_id = %device_id,
                conn_id = ?conn_id,
                "gc_expired_connections: cleaning up expired connection"
            );

            // Delete DB data for this connection.
            if let Err(e) = self.storage.delete_connection_data(user_id, device_id, conn_id.as_deref()).await {
                tracing::warn!(
                    error = %e,
                    user_id = %user_id,
                    device_id = %device_id,
                    conn_id = ?conn_id,
                    "gc_expired_connections: failed to delete connection data"
                );
                continue;
            }

            // Invalidate cache entries for this connection.
            self.invalidate_connection_cache(user_id, device_id, conn_id.as_deref()).await;

            expired_count += 1;
        }

        if expired_count > 0 {
            tracing::info!(
                expired_count = expired_count,
                user_id = %user_id,
                device_id = %device_id,
                "gc_expired_connections: cleaned up expired connections"
            );
        }
    }

    /// Invalidate all cache entries associated with a specific connection.
    ///
    /// W7+ 缓存治理：本函数此前只覆盖 3 个前缀，**漏掉 4 个 key**——
    /// extensions 的去重缓存（presence / account_data / receipts）和
    /// `e2ee:shared_users` 的前缀与已覆盖的三个都不匹配，连接过期后
    /// 只能等 TTL 自然过期，移动端频繁重连会持续产生孤儿 key。
    ///
    /// 剩余局限（已知，接受）：L2 里前缀下的 key 无法枚举——
    /// `get_keys_with_prefix` 只扫 L1，而 Redis 没有廉价的前缀删除原语，
    /// 只能靠各自 TTL 兜底。精确 key（第二类）用完整 key 调 `delete`，
    /// L1 + Redis + 跨实例广播三层都清，无此局限。
    ///
    /// 新增 per-connection 缓存键时**必须**同步登记到下面的清单，
    /// `tests::test_invalidate_connection_cache_covers_all_keys` 会锁住。
    pub(super) async fn invalidate_connection_cache(&self, user_id: &str, device_id: &str, conn_id: Option<&str>) {
        // ── 前缀类：一个前缀下可能挂多个 key（如每个 list / room 一条） ──
        //
        // 旧实现：for prefix { for key { delete(key) } } —— N×M 次串行 RTT。
        // 新实现：每个 prefix 的 key 收集到 Vec，用 delete_batch 一次 PIPELINE DEL。
        //         4N 次 RTT → 3 次 RTT（prefix_scanner + 3×pipeline）。
        let prefixes = [
            Self::list_snapshot_cache_key_prefix(user_id, device_id, conn_id),
            Self::e2ee_device_list_stream_cache_key_prefix(user_id, device_id, conn_id),
            Self::room_cache_key_prefix(user_id, device_id, conn_id),
        ];

        for prefix in prefixes {
            let keys = self.cache.get_keys_with_prefix(&prefix);
            if !keys.is_empty() {
                self.cache.delete_batch(&keys).await;
            }
        }

        // ── 精确 key 类：extensions 去重缓存，一个连接固定一条 ──
        //
        // 旧实现：for key { delete(key) } —— 5 次串行 RTT。
        // 新实现：futures::future::join_all 并发发出 5 个 delete，
        //         延迟重叠，总耗时 ≈ max(各 RTT) 而非 sum(各 RTT)。
        let exact_keys = [
            Self::presence_cache_key(user_id, device_id, conn_id),
            Self::account_data_cache_key(user_id, device_id, conn_id),
            Self::receipts_cache_key(user_id, device_id, conn_id),
            Self::e2ee_shared_users_cache_key(user_id, device_id, conn_id),
            Self::profile_updates_cache_key(user_id, device_id, conn_id),
        ];

        // 5 个精确 key 并发删除（各自 L1 + Redis + 广播，独立不变）。
        // 提前 borrow cache 以让闭包不捕获整个 &self——可满足 Send + 'static。
        let cache: &CacheManager = &self.cache;
        let deletes: Vec<_> = exact_keys.into_iter().map(|key| async move { cache.delete(&key).await }).collect();
        futures::future::join_all(deletes).await;
    }

    pub(super) fn list_snapshot_cache_key_prefix(user_id: &str, device_id: &str, conn_id: Option<&str>) -> String {
        match conn_id {
            Some(cid) => format!("sliding_sync:list:{user_id}:{device_id}:{cid}:"),
            None => format!("sliding_sync:list:{user_id}:{device_id}::"),
        }
    }

    pub(super) fn e2ee_device_list_stream_cache_key_prefix(
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> String {
        match conn_id {
            Some(cid) => format!("sliding_sync:e2ee:{user_id}:{device_id}:{cid}"),
            None => format!("sliding_sync:e2ee:{user_id}:{device_id}:"),
        }
    }

    pub(super) fn room_cache_key_prefix(user_id: &str, device_id: &str, conn_id: Option<&str>) -> String {
        match conn_id {
            Some(cid) => format!("sliding_sync:room:{user_id}:{device_id}:{cid}:"),
            None => format!("sliding_sync:room:{user_id}:{device_id}::"),
        }
    }
}
