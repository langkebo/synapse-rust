//! Paginated friend list: entry building, sorting, and cursor handling.

use super::*;

impl FriendRoomService {
    /// See [`get_friends_page`].
    pub async fn get_friends_page(
        &self,
        user_id: &str,
        request: FriendListRequest,
    ) -> Result<FriendListPage, FriendRoomError> {
        let room_id = self.create_friend_list_room(user_id).await?;

        // W5 热路径调优：shard 快照缓存（5s TTL），避免每次 get_friends_page 必读 DB。
        // 写路径 send_state_event(m.friends.list) 主动 delete，确保 strong consistency。
        // v6：缓存条目需要携带 displayname_updated_ts，避免旧结构丢失备注标记。
        let shard_cache_key = format!("friends:list:v6:snapshot:{}", room_id);
        let shards: Vec<(String, Value)> = match self.cache.get::<Vec<(String, Value)>>(&shard_cache_key).await {
            Ok(Some(cached)) => cached,
            Ok(None) => {
                let loaded = self.friend_storage.get_friend_list_all_shards(&room_id).await?;
                if let Err(e) = self.cache.set(&shard_cache_key, loaded.clone(), FRIEND_LIST_SNAPSHOT_TTL_SECS).await {
                    ::tracing::warn!(
                        room_id = %room_id,
                        error = %e,
                        "Failed to cache friend list shard snapshot"
                    );
                }
                loaded
            }
            Err(e) => {
                ::tracing::warn!(
                    room_id = %room_id,
                    error = %e,
                    "Friend shard snapshot read failed, falling back to DB"
                );
                self.friend_storage
                    .get_friend_list_all_shards(&room_id)
                    .await
                    .map_err(|e2| ApiError::database_with_context("Database error", &e2))?
            }
        };

        // W5 sharding：fan-out 读所有 shard，fan-in 合并成单一 content。
        // merge_friend_list_shards 返回的 version = max(各 shard version)，
        // 任何 shard 写一次都会让这个聚合 version +1，触发 sort_cache 失效。
        let content = merge_friend_list_shards(&shards);

        let version = content.get("version").and_then(|v| v.as_i64()).unwrap_or(1);
        // BE-10：上限与 HTTP 层校验口径统一为 200（原为 100，会让 `limit=150` 被静默
        // 截成 100）。web 层已严格校验 1..=200，这里保留 clamp 仅作纵深防御。
        let safe_limit = request.limit.clamp(1, 200);
        if let Some(cursor) = request.from.as_ref() {
            if cursor.sort_by != request.sort_by {
                return Err(FriendRoomError::InvalidInput(
                    "Friend list cursor sort order does not match request".to_string(),
                ));
            }
        }

        // W3+W6: 两层缓存 — 排序列表（per sort_by）+ 分页（per request）
        // 1) 排序缓存：不同 limit 共享同一排序结果，命中率提升 ~3x
        // 2) 分页在排序结果上即时应用，O(1) 取数
        //
        // W6 优化：v6 key-value 结构
        // - key: friends:list:v6:sort:{user_id}:{room_id}:{sort_by}（不含 version/fingerprint）
        // - value: FriendListSortCacheV6（内嵌 fingerprint，写入自然失效旧 value）
        // - 这解决 v5 中每个 shard 写入产生一条 Redis key（每次修改都增长键数）的问题
        // - 读取：get value → 比 fingerprint → 命中则用，未命中则 recompute
        // - 写入：set value（覆盖旧），写入自然失效旧 value
        //
        // 用每个 shard 自己的 version 构造 fingerprint：任一 shard 变动 → fingerprint 改变 → 缓存失效（见 W5 review Blocker 1）
        let shard_fingerprint = shards
            .iter()
            .map(|(k, shard_content)| {
                let v = shard_content.get("version").and_then(|x| x.as_i64()).unwrap_or(0);
                format!("{}:{}", k, v)
            })
            .collect::<Vec<_>>()
            .join("|");

        // v7: 固定 key，不含 fingerprint，fingerprint 在 value 内校验；升版清除不含备注标记的旧缓存条目
        let sort_cache_key = format!("friends:list:v7:sort:{}:{}:{}", user_id, room_id, request.sort_by);
        let mut sort_cache_hit = false;

        // 读取 v6 cache
        let sort_cache: FriendListSortCache = match self.cache.get::<FriendListSortCacheV6>(&sort_cache_key).await {
            Ok(Some(cached)) if cached.fingerprint == shard_fingerprint => {
                // v6 hit: fingerprint 匹配，复用排序结果
                sort_cache_hit = true;
                cached.to_v5() // convert to v5 for downstream compatibility
            }
            _ => {
                // v6 miss: fingerprint 不匹配或不存在 → 重新计算
                let raw_friends =
                    content.get("friends").and_then(|friends| friends.as_array()).cloned().unwrap_or_default();
                let friend_ids: Vec<String> = raw_friends
                    .iter()
                    .filter_map(|friend| friend.get("user_id").and_then(|value| value.as_str()).map(ToOwned::to_owned))
                    .collect();
                let profiles = self.user_storage.get_user_profiles_map(&friend_ids).await?;
                let presence_map = self.presence_storage.get_presence_snapshots(&friend_ids).await?;

                let mut items = Self::build_friend_entries(raw_friends, &profiles, &presence_map);
                Self::sort_friend_entries(&mut items, &request.sort_by);

                let v5_cache = FriendListSortCache {
                    version,
                    sort_by: request.sort_by.clone(),
                    total: items.len(),
                    items: items.clone(),
                    generated_ts: current_timestamp_millis(),
                };
                let v6_cache = FriendListSortCacheV6::from_v5(shard_fingerprint, v5_cache);

                if let Err(e) = self.cache.set(&sort_cache_key, v6_cache, FRIEND_LIST_CACHE_TTL_SECS).await {
                    ::tracing::warn!(
                        user_id = %user_id,
                        cache_key = %sort_cache_key,
                        error = %e,
                        "Failed to cache friend list sort result"
                    );
                }

                // Return v5 form (with items already populated)
                FriendListSortCache {
                    version,
                    sort_by: request.sort_by.clone(),
                    total: items.len(),
                    items,
                    generated_ts: current_timestamp_millis(),
                }
            }
        };

        // 借引用避免 Vec<FriendListEntry> 整体 move；paged_items 通过
        // .cloned() 显式 clone 命中的 50 个 entry，零额外 Vec 移动。
        let items: &[FriendListEntry] = &sort_cache.items;
        let total = sort_cache.total;
        // W6: cursor 翻页起点解析。partition_point 二分 O(log n)，
        // 消除 W3 review TODO 4 的 O(n) scan。
        let start_index = resolve_cursor_start_index(items, &request);
        let mut paged_items = items.iter().skip(start_index).take(safe_limit).cloned().collect::<Vec<_>>();
        // 排序缓存只按好友列表 shard version 失效，而用户资料/在线状态独立变化；
        // 这里对本页条目用最新资料与 presence 快照覆盖，避免昵称、头像、在线态最长滞后 300s。
        let page_user_ids: Vec<String> = paged_items.iter().map(|item| item.user_id.clone()).collect();
        if !page_user_ids.is_empty() {
            let profiles = self.user_storage.get_user_profiles_map(&page_user_ids).await?;
            let presence_map = self.presence_storage.get_presence_snapshots(&page_user_ids).await?;
            for item in &mut paged_items {
                if let Some(profile) = profiles.get(&item.user_id) {
                    item.username = Some(profile.username.clone());
                    // 用户显式设置的备注名优先，资料昵称只覆盖加好友时的旧快照。
                    if item.displayname_updated_ts.is_none() {
                        item.display_name = profile.displayname.clone();
                    }
                    item.avatar_url = profile.avatar_url.clone();
                }
                if let Some(snapshot) = presence_map.get(&item.user_id) {
                    item.presence = snapshot.presence.clone();
                    item.online = snapshot.presence == "online";
                    item.last_active_ts = snapshot.last_active_ts;
                    item.last_seen_ts = snapshot.last_active_ts;
                }
            }
        }
        let next_offset =
            request.from.is_none().then_some(start_index + paged_items.len()).filter(|next| *next < total);
        let next_batch = if start_index + paged_items.len() < total {
            paged_items
                .last()
                .map(|item| encode_friend_list_cursor(&Self::cursor_from_friend_entry(item, &request.sort_by)))
        } else {
            None
        };

        // 缓存语义：v4 路径下 `cached: true` 表示「排序结果复用」（即跳过了 DB 查询
        // 和排序计算），分页是 O(1) in-memory operation，本身不缓存。
        // 这与 v3 的 "整个 page 缓存" 语义不同，但 v3 在 limit 变体下命中率 ~0%，
        // v4 在 sort_by 不变时命中率 100%。
        let page = FriendListPage {
            room_id,
            items: paged_items,
            total,
            limit: safe_limit,
            offset: request.from.is_none().then_some(start_index),
            next_offset,
            next_batch,
            version,
            cached: sort_cache_hit,
            generated_ts: current_timestamp_millis(),
        };

        // 抑制 unused warning
        Ok(page)
    }

    /// See [`build_friend_entries`].
    pub(crate) fn build_friend_entries(
        raw_friends: Vec<serde_json::Value>,
        profiles: &HashMap<String, synapse_storage::UserProfile>,
        presence_map: &HashMap<String, synapse_storage::presence::PresenceSnapshot>,
    ) -> Vec<FriendListEntry> {
        raw_friends
            .into_iter()
            .filter_map(|friend| {
                let user_id = friend.get("user_id")?.as_str()?.to_string();
                let profile = profiles.get(&user_id);
                // 用户主动设置过的备注名必须保留；未设置时资料昵称优先于加好友时的旧快照。
                let displayname_updated_ts = friend.get("displayname_updated_ts").and_then(|value| value.as_i64());
                let displayname = if displayname_updated_ts.is_some() {
                    friend.get("displayname").and_then(|value| value.as_str()).map(ToOwned::to_owned)
                } else {
                    profile
                        .and_then(|value| value.displayname.clone())
                        .or_else(|| friend.get("displayname").and_then(|value| value.as_str()).map(ToOwned::to_owned))
                };
                let username = profile.map(|value| value.username.clone());
                let fallback_name = displayname.clone().or(username.clone()).unwrap_or_else(|| user_id.clone());
                let presence = presence_map
                    .get(&user_id)
                    .map_or_else(|| "offline".to_string(), |snapshot| snapshot.presence.clone());
                let last_active_ts = presence_map.get(&user_id).and_then(|snapshot| snapshot.last_active_ts);

                Some(FriendListEntry {
                    user_id,
                    username,
                    display_name: displayname,
                    displayname_updated_ts,
                    avatar_url: profile.and_then(|value| value.avatar_url.clone()),
                    note: friend.get("note").and_then(|value| value.as_str()).map(ToOwned::to_owned),
                    status: friend.get("status").and_then(|value| value.as_str()).unwrap_or("normal").to_string(),
                    online: presence == "online",
                    presence,
                    last_active_ts,
                    last_seen_ts: last_active_ts,
                    added_ts: friend.get("added_at").and_then(|value| value.as_i64()),
                    sort_letter: sort_letter_for(&fallback_name),
                    dm_room_id: friend.get("dm_room_id").and_then(|value| value.as_str()).map(ToOwned::to_owned),
                    dm_room_active: friend
                        .get("dm_room_active")
                        .and_then(|value| value.as_bool())
                        .unwrap_or_else(|| friend.get("dm_room_id").is_some()),
                    dm_room_state: friend.get("dm_room_state").and_then(|value| value.as_str()).map(ToOwned::to_owned),
                    dm_room_updated_ts: friend.get("dm_room_updated_ts").and_then(|value| value.as_i64()),
                    dm_room_affected_user_id: friend
                        .get("dm_room_affected_user_id")
                        .and_then(|value| value.as_str())
                        .map(ToOwned::to_owned),
                    dm_room_changed_by: friend
                        .get("dm_room_changed_by")
                        .and_then(|value| value.as_str())
                        .map(ToOwned::to_owned),
                    dm_room_reason: friend
                        .get("dm_room_reason")
                        .and_then(|value| value.as_str())
                        .map(ToOwned::to_owned),
                })
            })
            .collect()
    }

    /// See [`sort_friend_entries`].
    pub(crate) fn sort_friend_entries(items: &mut [FriendListEntry], sort_by: &str) {
        items.sort_by(|left, right| Self::compare_friend_entries(left, right, sort_by));
    }

    /// See [`compare_friend_entries`].
    pub(crate) fn compare_friend_entries(left: &FriendListEntry, right: &FriendListEntry, sort_by: &str) -> Ordering {
        match sort_by {
            "activity" => right
                .online
                .cmp(&left.online)
                .then_with(|| right.last_active_ts.cmp(&left.last_active_ts))
                .then_with(|| right.added_ts.cmp(&left.added_ts))
                .then_with(|| left.user_id.cmp(&right.user_id)),
            "recent" => right
                .added_ts
                .cmp(&left.added_ts)
                .then_with(|| right.last_active_ts.cmp(&left.last_active_ts))
                .then_with(|| left.user_id.cmp(&right.user_id)),
            _ => left
                .sort_letter
                .cmp(&right.sort_letter)
                .then_with(|| Self::friend_display_key(left).cmp(Self::friend_display_key(right)))
                .then_with(|| left.user_id.cmp(&right.user_id)),
        }
    }

    /// See [`compare_friend_entry_to_cursor`].
    pub(crate) fn compare_friend_entry_to_cursor(
        item: &FriendListEntry,
        cursor: &FriendListCursor,
        sort_by: &str,
    ) -> Ordering {
        match sort_by {
            "activity" => cursor
                .online
                .cmp(&item.online)
                .then_with(|| cursor.last_active_ts.cmp(&item.last_active_ts))
                .then_with(|| cursor.added_ts.cmp(&item.added_ts))
                .then_with(|| item.user_id.cmp(&cursor.user_id)),
            "recent" => cursor
                .added_ts
                .cmp(&item.added_ts)
                .then_with(|| cursor.last_active_ts.cmp(&item.last_active_ts))
                .then_with(|| item.user_id.cmp(&cursor.user_id)),
            _ => item
                .sort_letter
                .cmp(&cursor.sort_letter)
                .then_with(|| Self::friend_display_key(item).cmp(cursor.display_key.as_str()))
                .then_with(|| item.user_id.cmp(&cursor.user_id)),
        }
    }

    /// See [`cursor_from_friend_entry`].
    pub(crate) fn cursor_from_friend_entry(item: &FriendListEntry, sort_by: &str) -> FriendListCursor {
        FriendListCursor {
            sort_by: sort_by.to_string(),
            sort_letter: item.sort_letter.clone(),
            display_key: Self::friend_display_key(item).to_string(),
            online: item.online,
            last_active_ts: item.last_active_ts,
            added_ts: item.added_ts,
            user_id: item.user_id.clone(),
        }
    }

    /// See [`friend_display_key`].
    pub(crate) fn friend_display_key(item: &FriendListEntry) -> &str {
        item.display_name.as_deref().or(item.username.as_deref()).unwrap_or(item.user_id.as_str())
    }
}
