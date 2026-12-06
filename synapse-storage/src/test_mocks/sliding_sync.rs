use synapse_common::current_timestamp_millis;

/// The `InMemorySlidingSyncStore` struct.
// reason: 内存 fake 的状态容器：`Arc<RwLock<…>>` 的嵌套（复合键 HashMap / Vec 队列）就是该状态本身的形状，没有再抽类型别名的价值
#[allow(clippy::type_complexity)]
#[derive(Clone, Default)]
pub struct InMemorySlidingSyncStore {
    tokens: std::sync::Arc<
        tokio::sync::RwLock<
            std::collections::HashMap<(String, String, Option<String>), crate::sliding_sync::SlidingSyncToken>,
        >,
    >,
    lists: std::sync::Arc<
        tokio::sync::RwLock<
            std::collections::HashMap<(String, String, Option<String>, String), crate::sliding_sync::SlidingSyncList>,
        >,
    >,
    rooms: std::sync::Arc<
        tokio::sync::RwLock<
            std::collections::HashMap<(String, String, Option<String>, String), crate::sliding_sync::SlidingSyncRoom>,
        >,
    >,
    global_account_data: std::sync::Arc<tokio::sync::RwLock<std::collections::HashMap<String, serde_json::Value>>>,
    room_account_data:
        std::sync::Arc<tokio::sync::RwLock<std::collections::HashMap<(String, String), serde_json::Value>>>,
    receipts: std::sync::Arc<tokio::sync::RwLock<std::collections::HashMap<String, serde_json::Value>>>,
    next_id: std::sync::Arc<std::sync::atomic::AtomicI64>,
    /// B9: per-connection window of recently issued token rows, mirroring the
    /// bounded token list kept in `sliding_sync_tokens` (one row per sync).
    resume_window: std::sync::Arc<
        tokio::sync::RwLock<
            std::collections::HashMap<(String, String, Option<String>), Vec<crate::sliding_sync::SlidingSyncToken>>,
        >,
    >,
    /// S12: when true, `materialize_room_from_activity` returns a simulated
    /// sqlx::Error so tests can verify error-handling paths.
    fail_materialize: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// 3-R3: when true, `get_membership_room_ids` fails so tests can verify
    /// the reconcile failure path is observable and preserves materialised rows.
    fail_membership_room_ids: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl InMemorySlidingSyncStore {
    /// See [`new`].
    pub fn new() -> Self {
        Self::default()
    }

    /// S12: Set whether `materialize_room_from_activity` should return an error.
    pub fn set_fail_materialize(&self, fail: bool) {
        self.fail_materialize.store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    /// 3-R3: Set whether `get_membership_room_ids` should return an error.
    pub fn set_fail_membership_room_ids(&self, fail: bool) {
        self.fail_membership_room_ids.store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    fn key(user_id: &str, device_id: &str, conn_id: Option<&str>) -> (String, String, Option<String>) {
        (user_id.to_string(), device_id.to_string(), conn_id.map(|s| s.to_string()))
    }
}

#[async_trait::async_trait]
impl crate::sliding_sync::SlidingSyncStoreApi for InMemorySlidingSyncStore {
    async fn create_or_update_token(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        event_stream_pos: i64,
    ) -> Result<crate::sliding_sync::SlidingSyncToken, sqlx::Error> {
        let key = Self::key(user_id, device_id, conn_id);
        let now = current_timestamp_millis();
        let token_id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let token = crate::sliding_sync::SlidingSyncToken {
            id: token_id,
            user_id: user_id.to_string(),
            device_id: device_id.to_string(),
            conn_id: conn_id.map(|s| s.to_string()),
            token: format!("sst_{}", token_id),
            pos: token_id,
            created_ts: now,
            expires_at: Some(now + 1_800_000),
            event_stream_pos,
        };
        self.tokens.write().await.insert(key.clone(), token.clone());

        // B9: append to the bounded resume window (newest last), keeping 20.
        let mut window = self.resume_window.write().await;
        let rows = window.entry(key).or_default();
        rows.push(token.clone());
        let retain_from = rows.len().saturating_sub(20);
        rows.drain(..retain_from);

        Ok(token)
    }

    async fn get_token(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<Option<crate::sliding_sync::SlidingSyncToken>, sqlx::Error> {
        Ok(self.tokens.read().await.get(&Self::key(user_id, device_id, conn_id)).cloned())
    }

    async fn resolve_pos(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        pos: &str,
    ) -> Result<Option<crate::sliding_sync::SlidingSyncToken>, sqlx::Error> {
        let Ok(pos_i64) = pos.parse::<i64>() else {
            return Ok(None);
        };
        let now = current_timestamp_millis();
        let window = self.resume_window.read().await;
        let hit = window
            .get(&Self::key(user_id, device_id, conn_id))
            .and_then(|rows| rows.iter().find(|t| t.pos == pos_i64 && t.expires_at.is_none_or(|e| e > now)).cloned());
        Ok(hit)
    }

    async fn save_list(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
        sort: &[String],
        filters: Option<&crate::sliding_sync::SlidingSyncFilters>,
        room_subscription: Option<&serde_json::Value>,
        ranges: &[(u32, u32)],
    ) -> Result<crate::sliding_sync::SlidingSyncList, sqlx::Error> {
        let list_key_owned =
            (user_id.to_string(), device_id.to_string(), conn_id.map(|s| s.to_string()), list_key.to_string());
        let now = current_timestamp_millis();
        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let list = crate::sliding_sync::SlidingSyncList {
            id,
            user_id: user_id.to_string(),
            device_id: device_id.to_string(),
            conn_id: conn_id.map(|s| s.to_string()),
            list_key: list_key.to_string(),
            sort: serde_json::to_value(sort).unwrap_or_default(),
            filters: filters.map(|f| serde_json::to_value(f).unwrap_or_default()),
            room_subscription: room_subscription.cloned(),
            ranges: Some(serde_json::to_value(ranges).unwrap_or_default()),
            created_ts: now,
            updated_ts: now,
        };
        self.lists.write().await.insert(list_key_owned, list.clone());
        Ok(list)
    }

    async fn get_lists(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<Vec<crate::sliding_sync::SlidingSyncList>, sqlx::Error> {
        let uid = user_id.to_string();
        let did = device_id.to_string();
        let cid = conn_id.map(|s| s.to_string());
        Ok(self
            .lists
            .read()
            .await
            .iter()
            .filter(|((u, d, c, _), _)| *u == uid && *d == did && *c == cid)
            .map(|(_, v)| v.clone())
            .collect())
    }

    async fn delete_list(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
    ) -> Result<(), sqlx::Error> {
        let key = (user_id.to_string(), device_id.to_string(), conn_id.map(|s| s.to_string()), list_key.to_string());
        self.lists.write().await.remove(&key);
        Ok(())
    }

    async fn upsert_room(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
        list_key: Option<&str>,
        bump_stamp: i64,
        highlight_count: i32,
        notification_count: i32,
        is_dm: bool,
        is_encrypted: bool,
        is_tombstoned: bool,
        is_invited: bool,
        name: Option<&str>,
        avatar: Option<&str>,
        timestamp: i64,
    ) -> Result<crate::sliding_sync::SlidingSyncRoom, sqlx::Error> {
        let key = (user_id.to_string(), device_id.to_string(), conn_id.map(|s| s.to_string()), room_id.to_string());
        let now = current_timestamp_millis();
        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let room = crate::sliding_sync::SlidingSyncRoom {
            id,
            user_id: user_id.to_string(),
            device_id: device_id.to_string(),
            room_id: room_id.to_string(),
            conn_id: conn_id.map(|s| s.to_string()),
            list_key: list_key.map(|s| s.to_string()),
            bump_stamp: Some(bump_stamp),
            highlight_count,
            notification_count,
            is_dm,
            is_encrypted,
            is_tombstoned,
            is_invited,
            // B7: 内存替身不模拟 `m.room.create` 投影，一律按普通房间处理。
            room_type: None,
            name: name.map(|s| s.to_string()),
            avatar: avatar.map(|s| s.to_string()),
            timestamp: Some(timestamp),
            created_ts: now,
            updated_ts: now,
        };
        self.rooms.write().await.insert(key, room.clone());
        Ok(room)
    }

    async fn get_rooms_for_list(
        &self,
        query_params: crate::sliding_sync::SlidingSyncListQuery<'_>,
    ) -> Result<Vec<crate::sliding_sync::SlidingSyncRoom>, sqlx::Error> {
        let uid = query_params.user_id.to_string();
        let did = query_params.device_id.to_string();
        let cid = query_params.conn_id.map(|s| s.to_string());
        let lk = query_params.list_key.to_string();
        let mut rooms: Vec<_> = self
            .rooms
            .read()
            .await
            .iter()
            .filter(|((u, d, c, _), r)| *u == uid && *d == did && *c == cid && r.list_key.as_deref() == Some(&lk))
            .map(|(_, v)| v.clone())
            .collect();
        rooms.sort_by_key(|r| -r.bump_stamp.unwrap_or(0));
        let start = query_params.start as usize;
        let end = query_params.end as usize;
        if start >= rooms.len() {
            return Ok(Vec::new());
        }
        let end = end.min(rooms.len());
        Ok(rooms[start..end].to_vec())
    }

    async fn count_rooms_for_list(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
        list_key: &str,
        _filters: Option<&crate::sliding_sync::SlidingSyncFilters>,
    ) -> Result<i64, sqlx::Error> {
        let uid = user_id.to_string();
        let did = device_id.to_string();
        let cid = conn_id.map(|s| s.to_string());
        let lk = list_key.to_string();
        Ok(self
            .rooms
            .read()
            .await
            .iter()
            .filter(|((u, d, c, _), r)| *u == uid && *d == did && *c == cid && r.list_key.as_deref() == Some(&lk))
            .count() as i64)
    }

    async fn get_room(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
    ) -> Result<Option<crate::sliding_sync::SlidingSyncRoom>, sqlx::Error> {
        Ok(self
            .rooms
            .read()
            .await
            .get(&(user_id.to_string(), device_id.to_string(), conn_id.map(|s| s.to_string()), room_id.to_string()))
            .cloned())
    }

    async fn get_rooms_batch(
        &self,
        user_id: &str,
        device_id: &str,
        room_ids: &[String],
        conn_id: Option<&str>,
    ) -> Result<std::collections::HashMap<String, crate::sliding_sync::SlidingSyncRoom>, sqlx::Error> {
        let rooms = self.rooms.read().await;
        let cid = conn_id.map(|s| s.to_string());
        Ok(room_ids
            .iter()
            .filter_map(|room_id| {
                rooms
                    .get(&(user_id.to_string(), device_id.to_string(), cid.clone(), room_id.clone()))
                    .map(|room| (room_id.clone(), room.clone()))
            })
            .collect())
    }

    async fn materialize_room_from_activity(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
        _bump_event_types: Option<&[String]>,
    ) -> Result<Option<crate::sliding_sync::SlidingSyncRoom>, sqlx::Error> {
        // S12: support error injection for testing error-handling paths.
        if self.fail_materialize.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(sqlx::Error::Configuration("S12 test: simulated materialize failure".into()));
        }
        // For the mock, simply delegate to get_room — real impl queries
        // activity tables, but tests seed data via upsert_room.
        self.get_room(user_id, device_id, room_id, conn_id).await
    }

    async fn delete_room(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        self.rooms.write().await.remove(&(
            user_id.to_string(),
            device_id.to_string(),
            conn_id.map(|s| s.to_string()),
            room_id.to_string(),
        ));
        Ok(())
    }

    async fn get_membership_room_ids(&self, user_id: &str) -> Result<Vec<String>, sqlx::Error> {
        if self.fail_membership_room_ids.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(sqlx::Error::Configuration("3-R3 test: simulated membership failure".into()));
        }
        // 内存 fake 没有 `room_memberships`：把「该用户已物化的房间」当作成员
        // 关系全集。这样 B6 的 reconcile 对 fake 退化成幂等 no-op，不会删掉测试
        // 直接 `upsert_room` 预置的房间。
        let rooms = self.rooms.read().await;
        let mut room_ids: Vec<String> = rooms
            .keys()
            .filter(|(room_user, _, _, _)| room_user == user_id)
            .map(|(_, _, _, room_id)| room_id.clone())
            .collect();
        room_ids.sort();
        room_ids.dedup();
        Ok(room_ids)
    }

    async fn get_materialized_room_ids(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<Vec<String>, sqlx::Error> {
        let rooms = self.rooms.read().await;
        let cid = conn_id.map(|s| s.to_string());
        let mut room_ids: Vec<String> = rooms
            .keys()
            .filter(|(room_user, room_device, room_conn, _)| {
                room_user == user_id && room_device == device_id && *room_conn == cid
            })
            .map(|(_, _, _, room_id)| room_id.clone())
            .collect();
        room_ids.sort();
        room_ids.dedup();
        Ok(room_ids)
    }

    async fn delete_departed_rooms(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<u64, sqlx::Error> {
        // 内存 fake 没有 `room_memberships`，`get_membership_room_ids` 以「该用户已物化
        // 的房间」为成员全集 ⇒ 这条清理对它恒为空操作，但仍按真实参数语义过滤。
        let keep: std::collections::HashSet<String> =
            self.get_membership_room_ids(user_id).await?.into_iter().collect();
        let cid = conn_id.map(|s| s.to_string());
        let mut rooms = self.rooms.write().await;
        let before = rooms.len();
        rooms.retain(|(room_user, room_device, room_conn, room_id), _| {
            !(room_user == user_id && room_device == device_id && *room_conn == cid && !keep.contains(room_id))
        });
        Ok((before - rooms.len()) as u64)
    }

    async fn update_notification_counts(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
        highlight_count: i32,
        notification_count: i32,
    ) -> Result<(), sqlx::Error> {
        let key = (user_id.to_string(), device_id.to_string(), conn_id.map(|s| s.to_string()), room_id.to_string());
        if let Some(room) = self.rooms.write().await.get_mut(&key) {
            room.highlight_count = highlight_count;
            room.notification_count = notification_count;
        }
        Ok(())
    }

    async fn bump_room(
        &self,
        user_id: &str,
        device_id: &str,
        room_id: &str,
        conn_id: Option<&str>,
        bump_stamp: i64,
    ) -> Result<(), sqlx::Error> {
        let key = (user_id.to_string(), device_id.to_string(), conn_id.map(|s| s.to_string()), room_id.to_string());
        if let Some(room) = self.rooms.write().await.get_mut(&key) {
            room.bump_stamp = Some(bump_stamp);
        }
        Ok(())
    }

    async fn cleanup_expired_tokens(&self) -> Result<u64, sqlx::Error> {
        let now = current_timestamp_millis();
        let mut tokens = self.tokens.write().await;
        let before = tokens.len() as u64;
        tokens.retain(|_, t| t.expires_at.is_none_or(|e| e > now));
        Ok(before - tokens.len() as u64)
    }

    async fn list_room_token_sync(
        &self,
        _room_id: &str,
        limit: i64,
        _from: Option<&crate::sliding_sync::RoomTokenSyncCursor>,
    ) -> Result<Vec<crate::sliding_sync::AdminRoomTokenSyncEntry>, sqlx::Error> {
        // mock-ignores-param: 内存 fake 只按 (user, device, conn) 存 token，没有 room 维度与
        // (room_updated_ts, user_id, device_id) 游标序，无法据参数过滤/翻页
        let mut entries: Vec<_> = self
            .tokens
            .read()
            .await
            .iter()
            .take(limit as usize)
            .map(|((uid, did, cid), t)| crate::sliding_sync::AdminRoomTokenSyncEntry {
                user_id: uid.clone(),
                device_id: did.clone(),
                conn_id: cid.clone(),
                list_key: None,
                pos: Some(t.pos),
                token_created_ts: Some(t.created_ts),
                token_expires_at: t.expires_at,
                room_timestamp: Some(t.created_ts),
                room_updated_ts: t.created_ts,
                bump_stamp: Some(t.pos),
                highlight_count: 0,
                notification_count: 0,
                is_dm: false,
                is_encrypted: false,
                is_tombstoned: false,
                is_invited: false,
                name: None,
                avatar: None,
                is_expired: t.expires_at.is_some_and(|e| e <= current_timestamp_millis()),
            })
            .collect();
        entries.sort_by_key(|e| e.room_updated_ts);
        Ok(entries)
    }

    async fn count_room_token_sync(&self, _room_id: &str) -> Result<i64, sqlx::Error> {
        // mock-ignores-param: token 在该 fake 里没有 room 维度，计数即全部 token
        Ok(self.tokens.read().await.len() as i64)
    }

    async fn get_global_account_data(&self, user_id: &str) -> Result<serde_json::Value, sqlx::Error> {
        Ok(self
            .global_account_data
            .read()
            .await
            .get(user_id)
            .cloned()
            .unwrap_or(serde_json::Value::Object(Default::default())))
    }

    async fn get_room_account_data(
        &self,
        user_id: &str,
        room_ids: &[String],
    ) -> Result<serde_json::Value, sqlx::Error> {
        let data = self.room_account_data.read().await;
        let mut result = serde_json::Map::new();
        for room_id in room_ids {
            if let Some(v) = data.get(&(user_id.to_string(), room_id.clone())) {
                result.insert(room_id.clone(), v.clone());
            }
        }
        Ok(serde_json::Value::Object(result))
    }

    async fn get_receipts_for_rooms(&self, room_ids: &[String]) -> Result<serde_json::Value, sqlx::Error> {
        let data = self.receipts.read().await;
        let mut result = serde_json::Map::new();
        for room_id in room_ids {
            if let Some(v) = data.get(room_id) {
                result.insert(room_id.clone(), v.clone());
            }
        }
        Ok(serde_json::Value::Object(result))
    }

    async fn delete_connection_data(
        &self,
        user_id: &str,
        device_id: &str,
        conn_id: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let uid = user_id.to_string();
        let did = device_id.to_string();
        let cid = conn_id.map(|s| s.to_string());
        // Remove tokens
        self.tokens.write().await.remove(&Self::key(user_id, device_id, conn_id));
        // B9: the resume window dies with the connection
        self.resume_window.write().await.remove(&Self::key(user_id, device_id, conn_id));
        // Remove lists
        self.lists.write().await.retain(|(u, d, c, _), _| !(*u == uid && *d == did && *c == cid));
        // Remove rooms
        self.rooms.write().await.retain(|(u, d, c, _), _| !(*u == uid && *d == did && *c == cid));
        Ok(())
    }
}
