use super::*;
use sqlx::PgPool;
use synapse_common::current_timestamp_millis;

/// In-memory event store mirroring [`crate::event::EventStorage`].
#[derive(Clone)]
pub struct InMemoryEventStore {
    events: Arc<RwLock<HashMap<String, crate::event::RoomEvent>>>, // event_id → event
    // reason: 内存 fake 的状态容器：`Arc<RwLock<…>>` 的嵌套（复合键 HashMap / Vec 队列）就是该状态本身的形状，没有再抽类型别名的价值
    #[allow(clippy::type_complexity)]
    txn_dedup: Arc<RwLock<HashMap<(String, String, String), String>>>, // (user, room, txn) → event_id
    pool: Arc<PgPool>, // lazy pool for trait compat (never connected)
}

impl Default for InMemoryEventStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryEventStore {
    /// See [`new`].
    pub fn new() -> Self {
        // Lazily-built pool pointed at a non-routable address. Never used —
        // only constructed so service code that calls event_writer.pool() can
        // get a valid handle for `begin()`-style transactions (which our
        // mocked writers bypass internally).
        //
        // min_connections(0) prevents `connect_lazy` from spawning maintenance
        // tasks (heartbeat/idle-timeout) that require a Tokio runtime.  This
        // lets these mocks be used from both `#[test]` and `#[tokio::test]`
        // without panicking.
        // connect_lazy only errors on URL parse failure; the literal above is
        // guaranteed-valid, so unwrap is safe here. Allow both expect and
        // unwrap_used because the rest of the file also uses `unreachable!`
        // for similarly-contrived unreachable branches.
        #[allow(clippy::expect_used, clippy::unwrap_used)]
        let pool = sqlx::postgres::PgPoolOptions::new()
            .min_connections(0)
            .max_connections(1)
            .max_lifetime(None)
            .idle_timeout(None)
            .connect_lazy("postgresql://x:x@127.0.0.1:1/__inmem__")
            .expect("connect_lazy should not fail at construction");
        Self {
            events: Arc::new(RwLock::new(HashMap::new())),
            txn_dedup: Arc::new(RwLock::new(HashMap::new())),
            pool: Arc::new(pool),
        }
    }

    /// See [`create_event`].
    pub async fn create_event(
        &self,
        params: crate::event::CreateEventParams,
    ) -> Result<crate::event::RoomEvent, String> {
        let event = crate::event::RoomEvent {
            event_id: params.event_id.clone(),
            room_id: params.room_id.clone(),
            user_id: params.user_id.clone(),
            event_type: params.event_type.clone(),
            content: params.content.clone(),
            state_key: params.state_key.clone(),
            depth: 0,
            origin_server_ts: params.origin_server_ts,
            processed_ts: 1_700_000_000_000,
            not_before: 0,
            status: None,
            origin: String::new(),
            stream_ordering: None,
            redacts: params.redacts.clone(),
            unsigned: None,
        };
        self.events.write().await.insert(params.event_id, event.clone());
        Ok(event)
    }

    /// See [`get_event`].
    pub async fn get_event(&self, event_id: &str) -> Result<Option<crate::event::RoomEvent>, String> {
        Ok(self.events.read().await.get(event_id).cloned())
    }

    /// Set the `stream_ordering` on an existing event. Useful for testing
    /// `has_room_events_since` which checks `stream_ordering > since`.
    pub async fn set_stream_ordering(&self, event_id: &str, stream_ordering: i64) {
        let mut events = self.events.write().await;
        if let Some(event) = events.get_mut(event_id) {
            event.stream_ordering = Some(stream_ordering);
        }
    }

    /// See [`get_room_events`].
    pub async fn get_room_events(&self, room_id: &str, limit: i64) -> Result<Vec<crate::event::RoomEvent>, String> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        matched.truncate(limit as usize);
        Ok(matched)
    }

    /// See [`get_room_events_paginated`].
    pub async fn get_room_events_paginated(
        &self,
        room_id: &str,
        _from: Option<i64>,
        limit: i64,
        _direction: &str,
    ) -> Result<Vec<crate::event::RoomEvent>, String> {
        self.get_room_events(room_id, limit).await
    }

    /// See [`find_missing_event_ids`].
    pub async fn find_missing_event_ids(&self, event_ids: &[String]) -> Result<Vec<String>, String> {
        let events = self.events.read().await;
        Ok(event_ids.iter().filter(|id| !events.contains_key(*id)).cloned().collect())
    }

    /// See [`redact_event_content`].
    pub async fn redact_event_content(
        &self,
        event_id: &str,
        room_id: &str,
        _redaction_event_id: Option<&str>,
    ) -> Result<(), String> {
        let mut events = self.events.write().await;
        if let Some(event) = events.get_mut(event_id) {
            if event.room_id != room_id {
                return Ok(());
            }
            event.content = serde_json::json!({});
            event.event_type = "m.room.redaction".to_string();
        }
        Ok(())
    }

    /// See [`get_room_events_by_type`].
    pub async fn get_room_events_by_type(
        &self,
        room_id: &str,
        event_type: &str,
    ) -> Result<Vec<crate::event::RoomEvent>, String> {
        let events = self.events.read().await;
        let mut matched: Vec<_> =
            events.values().filter(|e| e.room_id == room_id && e.event_type == event_type).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        Ok(matched)
    }

    /// See [`count_room_events`].
    pub async fn count_room_events(&self, room_id: &str) -> Result<i64, String> {
        let events = self.events.read().await;
        Ok(events.values().filter(|e| e.room_id == room_id).count() as i64)
    }

    /// See [`get_state_event`].
    pub async fn get_state_event(
        &self,
        room_id: &str,
        event_type: &str,
        state_key: &str,
    ) -> Result<Option<crate::event::StateEvent>, String> {
        let events = self.events.read().await;
        let found = events
            .values()
            .filter(|e| e.room_id == room_id && e.event_type == event_type && e.state_key.as_deref() == Some(state_key))
            .max_by_key(|e| e.origin_server_ts)
            .cloned();
        Ok(found.map(|e| crate::event::StateEvent {
            event_id: e.event_id,
            room_id: e.room_id,
            sender: e.user_id.clone(),
            event_type: Some(e.event_type),
            content: e.content,
            state_key: e.state_key,
            unsigned: None,
            is_redacted: Some(false),
            origin_server_ts: e.origin_server_ts,
            depth: Some(e.depth),
            processed_ts: Some(e.processed_ts),
            not_before: Some(e.not_before),
            status: e.status,
            origin: Some(e.origin),
            user_id: Some(e.user_id),
            stream_ordering: e.stream_ordering,
            prev_events: None,
            auth_events: None,
            signatures: None,
            hashes: None,
        }))
    }

    /// See [`get_state_events_by_type`].
    pub async fn get_state_events_by_type(
        &self,
        room_id: &str,
        event_type: &str,
    ) -> Result<Vec<crate::event::StateEvent>, String> {
        let events = self.events.read().await;
        let mut by_state_key: HashMap<&str, &crate::event::RoomEvent> = HashMap::new();
        for event in events.values() {
            if event.room_id != room_id || event.event_type != event_type {
                continue;
            }
            let Some(key) = event.state_key.as_deref() else { continue };
            by_state_key
                .entry(key)
                .and_modify(|prev| {
                    if event.origin_server_ts > prev.origin_server_ts {
                        *prev = event;
                    }
                })
                .or_insert(event);
        }
        let mut results: Vec<crate::event::StateEvent> = by_state_key
            .into_values()
            .map(|e| crate::event::StateEvent {
                event_id: e.event_id.clone(),
                room_id: e.room_id.clone(),
                sender: e.user_id.clone(),
                event_type: Some(e.event_type.clone()),
                content: e.content.clone(),
                state_key: e.state_key.clone(),
                unsigned: None,
                is_redacted: Some(false),
                origin_server_ts: e.origin_server_ts,
                depth: Some(e.depth),
                processed_ts: Some(e.processed_ts),
                not_before: Some(e.not_before),
                status: e.status.clone(),
                origin: Some(e.origin.clone()),
                user_id: Some(e.user_id.clone()),
                stream_ordering: e.stream_ordering,
                prev_events: None,
                auth_events: None,
                signatures: None,
                hashes: None,
            })
            .collect();
        results.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        Ok(results)
    }

    /// See [`get_state_events_at_or_before`].
    pub async fn get_state_events_at_or_before(
        &self,
        room_id: &str,
        origin_server_ts: i64,
    ) -> Result<Vec<crate::event::StateEvent>, String> {
        let events = self.events.read().await;
        let mut by_state_key: HashMap<&str, &crate::event::RoomEvent> = HashMap::new();
        for event in events.values() {
            if event.room_id != room_id || event.origin_server_ts > origin_server_ts {
                continue;
            }
            let Some(key) = event.state_key.as_deref() else { continue };
            by_state_key
                .entry(key)
                .and_modify(|prev| {
                    if event.origin_server_ts > prev.origin_server_ts {
                        *prev = event;
                    }
                })
                .or_insert(event);
        }
        let mut results: Vec<crate::event::StateEvent> = by_state_key
            .into_values()
            .map(|e| crate::event::StateEvent {
                event_id: e.event_id.clone(),
                room_id: e.room_id.clone(),
                sender: e.user_id.clone(),
                event_type: Some(e.event_type.clone()),
                content: e.content.clone(),
                state_key: e.state_key.clone(),
                unsigned: None,
                is_redacted: Some(false),
                origin_server_ts: e.origin_server_ts,
                depth: Some(e.depth),
                processed_ts: Some(e.processed_ts),
                not_before: Some(e.not_before),
                status: e.status.clone(),
                origin: Some(e.origin.clone()),
                user_id: Some(e.user_id.clone()),
                stream_ordering: e.stream_ordering,
                prev_events: None,
                auth_events: None,
                signatures: None,
                hashes: None,
            })
            .collect();
        results.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        Ok(results)
    }

    /// See [`seed_events`].
    pub async fn seed_events(&self, events: Vec<crate::event::RoomEvent>) {
        let mut store = self.events.write().await;
        for event in events {
            store.insert(event.event_id.clone(), event);
        }
    }
}

// ── EventReader implementation for InMemoryEventStore ──────────────────

#[async_trait::async_trait]
impl crate::event::reader::EventReader for InMemoryEventStore {
    fn pool(&self) -> &Arc<sqlx::PgPool> {
        &self.pool
    }

    async fn get_event(&self, event_id: &str) -> Result<Option<crate::event::RoomEvent>, sqlx::Error> {
        Ok(self.events.read().await.get(event_id).cloned())
    }

    async fn get_room_events(&self, room_id: &str, limit: i64) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        matched.truncate(limit as usize);
        Ok(matched)
    }

    async fn get_room_events_paginated(
        &self,
        room_id: &str,
        _from: Option<i64>,
        limit: i64,
        _direction: &str,
    ) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        matched.truncate(limit as usize);
        Ok(matched)
    }

    async fn get_room_events_paginated_cursor(
        &self,
        room_id: &str,
        from: Option<(i64, Option<i64>)>,
        limit: i64,
        direction: &str,
    ) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let Some((ts, Some(stream))) = from else {
            let from_ts = from.map(|(ts, _)| ts);
            return crate::event::reader::EventReader::get_room_events_paginated(
                self, room_id, from_ts, limit, direction,
            )
            .await;
        };
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        if direction == "f" {
            matched.retain(|e| (e.origin_server_ts, e.stream_ordering.unwrap_or(0)) > (ts, stream));
            matched.sort_by_key(|e| (e.origin_server_ts, e.stream_ordering.unwrap_or(0)));
        } else {
            matched.retain(|e| (e.origin_server_ts, e.stream_ordering.unwrap_or(0)) < (ts, stream));
            matched.sort_by_key(|e| std::cmp::Reverse((e.origin_server_ts, e.stream_ordering.unwrap_or(0))));
        }
        matched.truncate(limit as usize);
        Ok(matched)
    }

    async fn get_room_events_batch(
        &self,
        room_ids: &[String],
        limit_per_room: i64,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::RoomEvent>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
        for (_eid, event) in events.iter() {
            if let Some(bucket) = result.get_mut(&event.room_id) {
                if bucket.len() < limit_per_room as usize {
                    bucket.push(event.clone());
                }
            }
        }
        for bucket in result.values_mut() {
            bucket.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        }
        Ok(result)
    }

    async fn get_room_events_batch_since(
        &self,
        room_ids: &[String],
        since: crate::event::SinceFilter,
        limit_per_room: i64,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::RoomEvent>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
        for (_eid, event) in events.iter() {
            match since {
                crate::event::SinceFilter::OriginServerTs(ts) => {
                    if event.origin_server_ts <= ts {
                        continue;
                    }
                }
                crate::event::SinceFilter::StreamOrdering(so) => {
                    if event.stream_ordering.unwrap_or(0) <= so {
                        continue;
                    }
                }
            }
            if let Some(bucket) = result.get_mut(&event.room_id) {
                if bucket.len() < limit_per_room as usize {
                    bucket.push(event.clone());
                }
            }
        }
        match since {
            crate::event::SinceFilter::OriginServerTs(_) => {
                for bucket in result.values_mut() {
                    bucket.sort_by_key(|e| e.origin_server_ts);
                }
            }
            crate::event::SinceFilter::StreamOrdering(_) => {
                for bucket in result.values_mut() {
                    bucket.sort_by_key(|e| e.stream_ordering.unwrap_or(0));
                }
            }
        }
        Ok(result)
    }

    async fn get_room_events_batch_since_filtered(
        &self,
        room_ids: &[String],
        since: crate::event::SinceFilter,
        limit_per_room: i64,
        _filter: &crate::event::EventQueryFilter,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        self.get_room_events_batch_since(room_ids, since, limit_per_room).await
    }

    async fn get_state_event(
        &self,
        room_id: &str,
        event_type: &str,
        state_key: &str,
    ) -> Result<Option<crate::event::StateEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let found = events
            .values()
            .filter(|e| e.room_id == room_id && e.event_type == event_type && e.state_key.as_deref() == Some(state_key))
            .max_by_key(|e| e.origin_server_ts)
            .cloned();
        Ok(found.map(|e| crate::event::StateEvent {
            event_id: e.event_id,
            room_id: e.room_id,
            sender: e.user_id.clone(),
            event_type: Some(e.event_type.clone()),
            content: e.content.clone(),
            state_key: e.state_key.clone(),
            unsigned: None,
            is_redacted: Some(false),
            origin_server_ts: e.origin_server_ts,
            depth: Some(e.depth),
            processed_ts: Some(e.processed_ts),
            not_before: Some(e.not_before),
            status: e.status,
            origin: Some(e.origin),
            user_id: Some(e.user_id),
            stream_ordering: e.stream_ordering,
            prev_events: None,
            auth_events: None,
            signatures: None,
            hashes: None,
        }))
    }

    async fn get_state_events(&self, room_id: &str) -> Result<Vec<crate::event::StateEvent>, sqlx::Error> {
        // The in-memory store has no `state_groups` at all, so its "current state"
        // *is* the derivation — which is what the seeding write path reads.
        self.derive_state_from_event_log(room_id).await
    }

    async fn derive_state_from_event_log(&self, room_id: &str) -> Result<Vec<crate::event::StateEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let matched: Vec<_> = events
            .values()
            .filter(|e| e.room_id == room_id && e.state_key.is_some())
            .map(|e| crate::event::StateEvent {
                event_id: e.event_id.clone(),
                room_id: e.room_id.clone(),
                sender: e.user_id.clone(),
                event_type: Some(e.event_type.clone()),
                content: e.content.clone(),
                state_key: e.state_key.clone(),
                unsigned: None,
                is_redacted: Some(false),
                origin_server_ts: e.origin_server_ts,
                depth: Some(e.depth),
                processed_ts: Some(e.processed_ts),
                not_before: Some(e.not_before),
                status: e.status.clone(),
                origin: Some(e.origin.clone()),
                user_id: Some(e.user_id.clone()),
                stream_ordering: e.stream_ordering,
                prev_events: None,
                auth_events: None,
                signatures: None,
                hashes: None,
            })
            .collect();
        Ok(matched)
    }

    async fn get_state_events_by_type(
        &self,
        room_id: &str,
        event_type: &str,
    ) -> Result<Vec<crate::event::StateEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut by_state_key: HashMap<&str, &crate::event::RoomEvent> = HashMap::new();
        for event in events.values() {
            if event.room_id != room_id || event.event_type != event_type {
                continue;
            }
            let Some(key) = event.state_key.as_deref() else { continue };
            by_state_key
                .entry(key)
                .and_modify(|prev| {
                    if event.origin_server_ts > prev.origin_server_ts {
                        *prev = event;
                    }
                })
                .or_insert(event);
        }
        let mut results: Vec<crate::event::StateEvent> = by_state_key
            .into_values()
            .map(|e| crate::event::StateEvent {
                event_id: e.event_id.clone(),
                room_id: e.room_id.clone(),
                sender: e.user_id.clone(),
                event_type: Some(e.event_type.clone()),
                content: e.content.clone(),
                state_key: e.state_key.clone(),
                unsigned: None,
                is_redacted: Some(false),
                origin_server_ts: e.origin_server_ts,
                depth: Some(e.depth),
                processed_ts: Some(e.processed_ts),
                not_before: Some(e.not_before),
                status: e.status.clone(),
                origin: Some(e.origin.clone()),
                user_id: Some(e.user_id.clone()),
                stream_ordering: e.stream_ordering,
                prev_events: None,
                auth_events: None,
                signatures: None,
                hashes: None,
            })
            .collect();
        results.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        Ok(results)
    }

    async fn get_state_events_at_or_before(
        &self,
        room_id: &str,
        origin_server_ts: i64,
    ) -> Result<Vec<crate::event::StateEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut by_state_key: HashMap<&str, &crate::event::RoomEvent> = HashMap::new();
        for event in events.values() {
            if event.room_id != room_id || event.origin_server_ts > origin_server_ts {
                continue;
            }
            let Some(key) = event.state_key.as_deref() else { continue };
            by_state_key
                .entry(key)
                .and_modify(|prev| {
                    if event.origin_server_ts > prev.origin_server_ts {
                        *prev = event;
                    }
                })
                .or_insert(event);
        }
        let mut results: Vec<crate::event::StateEvent> = by_state_key
            .into_values()
            .map(|e| crate::event::StateEvent {
                event_id: e.event_id.clone(),
                room_id: e.room_id.clone(),
                sender: e.user_id.clone(),
                event_type: Some(e.event_type.clone()),
                content: e.content.clone(),
                state_key: e.state_key.clone(),
                unsigned: None,
                is_redacted: Some(false),
                origin_server_ts: e.origin_server_ts,
                depth: Some(e.depth),
                processed_ts: Some(e.processed_ts),
                not_before: Some(e.not_before),
                status: e.status.clone(),
                origin: Some(e.origin.clone()),
                user_id: Some(e.user_id.clone()),
                stream_ordering: e.stream_ordering,
                prev_events: None,
                auth_events: None,
                signatures: None,
                hashes: None,
            })
            .collect();
        results.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        Ok(results)
    }

    async fn get_events_map(
        &self,
        event_ids: &[String],
    ) -> Result<HashMap<String, crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        Ok(event_ids.iter().filter_map(|id| events.get(id).map(|e| (id.clone(), e.clone()))).collect())
    }

    async fn get_max_origin_server_ts_for_room(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let events = self.events.read().await;
        Ok(events.values().filter(|e| e.room_id == room_id).map(|e| e.origin_server_ts).max().unwrap_or(0))
    }

    async fn get_latest_event_ids_in_room(&self, room_id: &str, limit: i64) -> Result<Vec<String>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        matched.truncate(limit as usize);
        Ok(matched.into_iter().map(|e| e.event_id).collect())
    }

    async fn count_room_events_by_status(&self, room_id: &str, status: &str) -> Result<i64, sqlx::Error> {
        let events = self.events.read().await;
        Ok(events.values().filter(|e| e.room_id == room_id && e.status.as_deref() == Some(status)).count() as i64)
    }

    async fn get_room_stats(&self, room_id: &str) -> Result<crate::event::RoomEventStats, sqlx::Error> {
        let events = self.events.read().await;
        let mut stats = crate::event::RoomEventStats::default();
        for event in events.values().filter(|e| e.room_id == room_id) {
            stats.total_events += 1;
            if event.state_key.is_some() {
                stats.total_state_events += 1;
            }
            if event.event_type == "m.room.message" {
                stats.total_messages += 1;
                if event
                    .content
                    .get("msgtype")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| t == "m.image" || t == "m.video" || t == "m.file" || t == "m.audio")
                {
                    stats.total_media += 1;
                }
            }
        }
        Ok(stats)
    }

    async fn get_ephemeral_events(
        &self,
        _room_id: &str,
        _now: i64,
        _limit: i64,
    ) -> Result<Vec<crate::event::RoomEphemeralEvent>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn get_ephemeral_events_batch(
        &self,
        room_ids: &[String],
        _now: i64,
        _limit: i64,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEphemeralEvent>>, sqlx::Error> {
        Ok(room_ids.iter().map(|id| (id.clone(), Vec::new())).collect())
    }

    async fn get_state_events_batch(
        &self,
        room_ids: &[String],
    ) -> Result<HashMap<String, Vec<crate::event::StateEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::StateEvent>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
        for event in events.values() {
            if let Some(bucket) = result.get_mut(&event.room_id) {
                if event.state_key.is_some() {
                    bucket.push(crate::event::StateEvent {
                        event_id: event.event_id.clone(),
                        room_id: event.room_id.clone(),
                        sender: event.user_id.clone(),
                        event_type: Some(event.event_type.clone()),
                        content: event.content.clone(),
                        state_key: event.state_key.clone(),
                        unsigned: None,
                        is_redacted: Some(false),
                        origin_server_ts: event.origin_server_ts,
                        depth: Some(event.depth),
                        processed_ts: Some(event.processed_ts),
                        not_before: Some(event.not_before),
                        status: event.status.clone(),
                        origin: Some(event.origin.clone()),
                        user_id: Some(event.user_id.clone()),
                        stream_ordering: event.stream_ordering,
                        prev_events: None,
                        auth_events: None,
                        signatures: None,
                        hashes: None,
                    });
                }
            }
        }
        Ok(result)
    }

    async fn get_state_events_by_type_batch(
        &self,
        room_ids: &[String],
        event_type: &str,
    ) -> Result<HashMap<String, Vec<crate::event::StateEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::StateEvent>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
        for event in events.values() {
            if let Some(bucket) = result.get_mut(&event.room_id) {
                if event.state_key.is_some() && event.event_type == event_type {
                    bucket.push(crate::event::StateEvent {
                        event_id: event.event_id.clone(),
                        room_id: event.room_id.clone(),
                        sender: event.user_id.clone(),
                        event_type: Some(event.event_type.clone()),
                        content: event.content.clone(),
                        state_key: event.state_key.clone(),
                        unsigned: None,
                        is_redacted: Some(false),
                        origin_server_ts: event.origin_server_ts,
                        depth: Some(event.depth),
                        processed_ts: Some(event.processed_ts),
                        not_before: Some(event.not_before),
                        status: event.status.clone(),
                        origin: Some(event.origin.clone()),
                        user_id: Some(event.user_id.clone()),
                        stream_ordering: event.stream_ordering,
                        prev_events: None,
                        auth_events: None,
                        signatures: None,
                        hashes: None,
                    });
                }
            }
        }
        Ok(result)
    }

    async fn get_state_events_since_batch(
        &self,
        room_ids: &[String],
        since: crate::event::SinceFilter,
    ) -> Result<HashMap<String, Vec<crate::event::StateEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let filter_by = match since {
            crate::event::SinceFilter::OriginServerTs(ts) => {
                Box::new(move |e: &&crate::event::RoomEvent| e.state_key.is_some() && e.origin_server_ts > ts)
                    as Box<dyn Fn(&&crate::event::RoomEvent) -> bool>
            }
            crate::event::SinceFilter::StreamOrdering(ord) => Box::new(move |e: &&crate::event::RoomEvent| {
                e.state_key.is_some() && e.stream_ordering.unwrap_or(0) > ord
            }),
        };
        let mut result: HashMap<String, Vec<crate::event::StateEvent>> =
            room_ids.iter().map(|id| (id.clone(), Vec::new())).collect();
        for event in events.values().filter(filter_by) {
            if let Some(bucket) = result.get_mut(&event.room_id) {
                bucket.push(crate::event::StateEvent {
                    event_id: event.event_id.clone(),
                    room_id: event.room_id.clone(),
                    sender: event.user_id.clone(),
                    event_type: Some(event.event_type.clone()),
                    content: event.content.clone(),
                    state_key: event.state_key.clone(),
                    unsigned: None,
                    is_redacted: Some(false),
                    origin_server_ts: event.origin_server_ts,
                    depth: Some(event.depth),
                    processed_ts: Some(event.processed_ts),
                    not_before: Some(event.not_before),
                    status: event.status.clone(),
                    origin: Some(event.origin.clone()),
                    user_id: Some(event.user_id.clone()),
                    stream_ordering: event.stream_ordering,
                    prev_events: None,
                    auth_events: None,
                    signatures: None,
                    hashes: None,
                });
            }
        }
        Ok(result)
    }

    async fn get_membership_state_keys_since_batch(
        &self,
        room_ids: &[String],
        _since: crate::event::SinceFilter,
    ) -> Result<HashMap<String, HashSet<String>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, HashSet<String>> =
            room_ids.iter().map(|id| (id.clone(), HashSet::new())).collect();
        for event in events.values() {
            if event.event_type == "m.room.member" {
                if let Some(ref state_key) = event.state_key {
                    if let Some(bucket) = result.get_mut(&event.room_id) {
                        bucket.insert(state_key.clone());
                    }
                }
            }
        }
        Ok(result)
    }

    async fn get_state_change_timestamps_batch(
        &self,
        room_ids: &[String],
        _since: crate::event::SinceFilter,
    ) -> Result<HashMap<String, i64>, sqlx::Error> {
        Ok(room_ids.iter().map(|id| (id.clone(), 0)).collect())
    }

    async fn get_room_events_batch_filtered(
        &self,
        room_ids: &[String],
        limit_per_room: i64,
        _filter: &crate::event::EventQueryFilter,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        self.get_room_events_batch(room_ids, limit_per_room).await
    }

    async fn has_room_events_since(&self, room_ids: &[String], since: i64) -> Result<bool, sqlx::Error> {
        let events = self.events.read().await;
        for event in events.values() {
            if room_ids.contains(&event.room_id) {
                if let Some(so) = event.stream_ordering {
                    if so > since {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    async fn find_missing_event_ids(&self, event_ids: &[String]) -> Result<Vec<String>, sqlx::Error> {
        let events = self.events.read().await;
        Ok(event_ids.iter().filter(|id| !events.contains_key(*id)).cloned().collect())
    }

    async fn get_missing_events_between(
        &self,
        _room_id: &str,
        _earliest_events: &[String],
        _latest_events: &[String],
        _limit: i64,
    ) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn get_forward_extremities_count(&self, room_id: &str) -> Result<i64, sqlx::Error> {
        let events = self.events.read().await;
        Ok(events.values().filter(|e| e.room_id == room_id).count() as i64)
    }

    async fn get_event_graph_fields(
        &self,
        event_id: &str,
    ) -> Result<Option<crate::event::PersistedGraphFields>, sqlx::Error> {
        // The in-memory store models `depth` but not `prev_events` /
        // `auth_events` (its `create_event_with_graph` drops them), so those stay
        // `None` — consumers must see an incomplete row, exactly as they would
        // for a real row written by the plain path.
        let events = self.events.read().await;
        Ok(events.get(event_id).map(|event| crate::event::PersistedGraphFields {
            depth: Some(event.depth),
            prev_events: None,
            auth_events: None,
        }))
    }

    async fn find_event_id_by_timestamp(
        &self,
        room_id: &str,
        ts: i64,
        forward: bool,
    ) -> Result<Option<(String, i64)>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).collect();
        if forward {
            matched.sort_by_key(|e| e.origin_server_ts);
        } else {
            matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        }
        let found = if forward {
            matched.iter().find(|e| e.origin_server_ts >= ts)
        } else {
            matched.iter().find(|e| e.origin_server_ts <= ts)
        };
        Ok(found.map(|e| (e.event_id.clone(), e.origin_server_ts)))
    }

    async fn get_events_before_context(
        &self,
        _room_id: &str,
        _before_ts: i64,
        _limit: i64,
    ) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn get_events_after_context(
        &self,
        _room_id: &str,
        _after_ts: i64,
        _limit: i64,
    ) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn get_room_events_by_type(
        &self,
        room_id: &str,
        event_type: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> =
            events.values().filter(|e| e.room_id == room_id && e.event_type == event_type).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        Ok(matched.into_iter().skip(offset as usize).take(limit as usize).collect())
    }

    async fn get_pending_room_events(
        &self,
        room_id: &str,
        limit: i64,
    ) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events.values().filter(|e| e.room_id == room_id).cloned().collect();
        matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
        matched.truncate(limit as usize);
        Ok(matched)
    }

    async fn get_daily_message_count(&self) -> Result<i64, sqlx::Error> {
        let one_day_ago = current_timestamp_millis() - 86_400_000;
        let events = self.events.read().await;
        Ok(events.values().filter(|e| e.origin_server_ts >= one_day_ago).count() as i64)
    }

    async fn get_event_signatures(&self, _event_id: &str) -> Result<Vec<crate::event::EventSignature>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn search_room_messages_admin(
        &self,
        _room_id: &str,
        _search_pattern: &str,
        _limit: i64,
        _start_ts: Option<i64>,
        _end_ts: Option<i64>,
    ) -> Result<Vec<serde_json::Value>, sqlx::Error> {
        Ok(Vec::new())
    }

    async fn check_room_has_encryption(&self, room_id: &str) -> Result<bool, sqlx::Error> {
        let events = self.events.read().await;
        Ok(events
            .values()
            .any(|e| e.room_id == room_id && e.event_type == "m.room.encryption" && e.state_key.is_some()))
    }

    async fn get_room_events_after_stream_ordering(
        &self,
        room_id: &str,
        after: i64,
        limit: i64,
    ) -> Result<Vec<crate::event::RoomEvent>, sqlx::Error> {
        let events = self.events.read().await;
        let mut matched: Vec<_> = events
            .values()
            .filter(|e| e.room_id == room_id && e.stream_ordering.unwrap_or(0) > after)
            .cloned()
            .collect();
        matched.sort_by_key(|e| e.stream_ordering.unwrap_or(0));
        // 与真实实现语义一致：超限时保留最新的 limit 条
        if matched.len() > limit as usize {
            matched = matched.split_off(matched.len() - limit as usize);
        }
        Ok(matched)
    }

    async fn get_room_events_latest_batch(
        &self,
        rooms: &[(String, i64)],
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::RoomEvent>> = HashMap::new();
        for (room_id, limit) in rooms {
            let mut matched: Vec<_> = events.values().filter(|e| &e.room_id == room_id).cloned().collect();
            matched.sort_by_key(|e| std::cmp::Reverse(e.origin_server_ts));
            matched.truncate(*limit as usize);
            if !matched.is_empty() {
                result.insert(room_id.clone(), matched);
            }
        }
        Ok(result)
    }

    async fn get_room_events_after_stream_ordering_batch(
        &self,
        rooms: &[(String, i64)],
        after: i64,
    ) -> Result<HashMap<String, Vec<crate::event::RoomEvent>>, sqlx::Error> {
        let events = self.events.read().await;
        let mut result: HashMap<String, Vec<crate::event::RoomEvent>> = HashMap::new();
        for (room_id, limit) in rooms {
            let mut matched: Vec<_> = events
                .values()
                .filter(|e| &e.room_id == room_id && e.stream_ordering.unwrap_or(0) > after)
                .cloned()
                .collect();
            matched.sort_by_key(|e| std::cmp::Reverse(e.stream_ordering.unwrap_or(0)));
            matched.truncate(*limit as usize);
            matched.reverse();
            if !matched.is_empty() {
                result.insert(room_id.clone(), matched);
            }
        }
        Ok(result)
    }

    async fn get_max_stream_ordering(&self) -> Result<i64, sqlx::Error> {
        let events = self.events.read().await;
        Ok(events.values().filter_map(|e| e.stream_ordering).max().unwrap_or(0))
    }

    async fn get_event_id_by_txn(
        &self,
        user_id: &str,
        room_id: &str,
        txn_id: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let dedup = self.txn_dedup.read().await;
        Ok(dedup.get(&(user_id.to_string(), room_id.to_string(), txn_id.to_string())).cloned())
    }

    // ── unread counts / room state copy (moved from RoomStorage) ───────

    async fn get_unread_counts(
        &self,
        room_id: &str,
        _user_id: &str,
        _visibility_floor_ts: i64,
    ) -> Result<crate::room::RoomUnreadCounts, sqlx::Error> {
        Ok(crate::room::RoomUnreadCounts { room_id: room_id.to_string(), highlight_count: 0, notification_count: 0 })
    }

    async fn get_unread_counts_batch(
        &self,
        room_floors: &[(String, i64)],
        _user_id: &str,
    ) -> Result<Vec<crate::room::RoomUnreadCounts>, sqlx::Error> {
        Ok(room_floors
            .iter()
            .map(|(room_id, _)| crate::room::RoomUnreadCounts {
                room_id: room_id.clone(),
                highlight_count: 0,
                notification_count: 0,
            })
            .collect())
    }

    async fn calculate_event_depth(&self, _room_id: &str, _prev_events: &[String]) -> Result<i64, sqlx::Error> {
        // In-memory mock returns depth 1
        Ok(1)
    }

    async fn get_forward_extremities_in_room(&self, _room_id: &str, _limit: i64) -> Result<Vec<String>, sqlx::Error> {
        // In-memory mock returns empty extremities
        Ok(vec![])
    }

    async fn get_membership_boundary(
        &self,
        room_id: &str,
        user_id: &str,
        include_invites: bool,
    ) -> Result<Option<crate::event::MembershipBoundary>, sqlx::Error> {
        // Mirrors the SQL: the earliest `m.room.member` event for `user_id` whose
        // `content.membership` is one of the allowed values, returning **both**
        // coordinates of that one row. `None` when the mock holds no such event,
        // which callers read as "never entitled".
        let events = self.events.read().await;
        let boundary = events
            .values()
            .filter(|event| {
                event.room_id == room_id
                    && event.event_type == "m.room.member"
                    && event.state_key.as_deref() == Some(user_id)
            })
            .filter(|event| match event.content.get("membership").and_then(|v| v.as_str()) {
                Some("join") => true,
                Some("invite") => include_invites,
                _ => false,
            })
            .filter_map(|event| {
                event.stream_ordering.map(|stream_ordering| crate::event::MembershipBoundary {
                    stream_ordering,
                    origin_server_ts: event.origin_server_ts,
                })
            })
            .min_by_key(|boundary| boundary.stream_ordering);
        Ok(boundary)
    }
}

// ── EventWriter implementation for InMemoryEventStore ──────────────────

#[async_trait::async_trait]
impl crate::event::writer::EventWriter for InMemoryEventStore {
    fn pool(&self) -> &Arc<sqlx::PgPool> {
        &self.pool
    }

    async fn create_event(
        &self,
        params: crate::event::CreateEventParams,
        _tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<crate::event::RoomEvent, sqlx::Error> {
        let event = crate::event::RoomEvent {
            event_id: params.event_id.clone(),
            room_id: params.room_id,
            user_id: params.user_id,
            event_type: params.event_type,
            content: params.content,
            state_key: params.state_key,
            depth: 0,
            origin_server_ts: params.origin_server_ts,
            processed_ts: current_timestamp_millis(),
            not_before: 0,
            status: Some("processed".to_string()),
            origin: "self".to_string(),
            stream_ordering: Some(0),
            redacts: params.redacts,
            unsigned: None,
        };
        self.events.write().await.insert(event.event_id.clone(), event.clone());
        Ok(event)
    }

    async fn update_event_signatures_and_hashes(
        &self,
        _event_id: &str,
        _signatures: &serde_json::Value,
        _hashes: &serde_json::Value,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }

    async fn update_event_unsigned(&self, _event_id: &str, _unsigned: &serde_json::Value) -> Result<(), sqlx::Error> {
        // No-op: this mock stores `RoomEvent` (the write model), which has no
        // `unsigned` column; the read model that carries it (`StateEvent`) is
        // only produced by the real storage. The stripped-state path is covered
        // against a real pool in `federation_existence_leak_tests`.
        Ok(())
    }

    async fn redact_event_content(
        &self,
        event_id: &str,
        room_id: &str,
        _redaction_event_id: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let mut events = self.events.write().await;
        if let Some(event) = events.get_mut(event_id) {
            if event.room_id != room_id {
                return Ok(());
            }
            event.content = serde_json::json!({});
        }
        Ok(())
    }

    async fn create_event_with_graph(
        &self,
        params: crate::event::CreateEventParams,
        _prev_events: &[String],
        _auth_events: &[String],
        depth: i64,
        _tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<crate::event::RoomEvent, sqlx::Error> {
        let _ = depth;
        let event = crate::event::RoomEvent {
            event_id: params.event_id.clone(),
            room_id: params.room_id,
            user_id: params.user_id,
            event_type: params.event_type,
            content: params.content,
            state_key: params.state_key,
            depth,
            origin_server_ts: params.origin_server_ts,
            processed_ts: current_timestamp_millis(),
            not_before: 0,
            status: None,
            origin: String::new(),
            stream_ordering: None,
            redacts: params.redacts,
            unsigned: None,
        };
        self.events.write().await.insert(event.event_id.clone(), event.clone());
        Ok(event)
    }

    async fn create_outlier_event(
        &self,
        params: crate::event::CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        _tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<crate::event::RoomEvent, sqlx::Error> {
        // The mock keeps no DAG tables, so "no edges" and "edges" are the same
        // here; delegate so the stored shape matches the Postgres path.
        self.create_event_with_pdu(
            params,
            crate::event::PduGraphFields {
                depth: Some(depth),
                prev_events: Some(prev_events.to_vec()),
                auth_events: Some(auth_events.to_vec()),
            },
            None,
        )
        .await
    }

    async fn save_event_signature(
        &self,
        _event_id: &str,
        _user_id: &str,
        _device_id: &str,
        _signature: &str,
        _key_id: &str,
        _created_ts: i64,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }

    async fn report_event(
        &self,
        _event_id: &str,
        _room_id: &str,
        _reported_user_id: &str,
        _reporter_user_id: &str,
        _reason: Option<&str>,
        _score: i32,
    ) -> Result<i64, sqlx::Error> {
        Ok(0)
    }

    async fn add_ephemeral_event(
        &self,
        _room_id: &str,
        _user_id: &str,
        _event_type: &str,
        _content: &serde_json::Value,
        _stream_id: i64,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }

    async fn upsert_ephemeral_event(
        &self,
        _room_id: &str,
        _user_id: &str,
        _event_type: &str,
        _content: &serde_json::Value,
        _stream_id: i64,
        _created_ts: i64,
        _expires_at: Option<i64>,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }

    async fn delete_ephemeral_event(
        &self,
        _room_id: &str,
        _event_type: &str,
        _user_id: &str,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }

    async fn delete_remote_events_before(
        &self,
        room_id: &str,
        timestamp: i64,
        dry_run: bool,
    ) -> Result<u64, sqlx::Error> {
        let mut events = self.events.write().await;
        let matching: Vec<String> = events
            .iter()
            .filter(|(_, e)| e.room_id == room_id && e.origin_server_ts < timestamp && e.event_type != "m.room.create")
            .map(|(id, _)| id.clone())
            .collect();
        let count = matching.len() as u64;
        if !dry_run {
            for id in &matching {
                events.remove(id);
            }
        }
        Ok(count)
    }

    async fn upsert_power_levels_event(
        &self,
        event_id: &str,
        room_id: &str,
        user_id: &str,
        content: serde_json::Value,
        origin_server_ts: i64,
        _sender: &str,
    ) -> Result<(), sqlx::Error> {
        use crate::event::RoomEvent;
        self.events.write().await.insert(
            event_id.to_string(),
            RoomEvent {
                event_id: event_id.to_string(),
                room_id: room_id.to_string(),
                user_id: user_id.to_string(),
                event_type: "m.room.power_levels".to_string(),
                content,
                state_key: Some(String::new()),
                depth: 0,
                origin_server_ts,
                processed_ts: 0,
                not_before: 0,
                status: None,
                origin: String::new(),
                stream_ordering: None,
                redacts: None,
                unsigned: None,
            },
        );
        Ok(())
    }

    async fn record_event_txn(
        &self,
        user_id: &str,
        room_id: &str,
        txn_id: &str,
        event_id: &str,
    ) -> Result<bool, sqlx::Error> {
        let mut dedup = self.txn_dedup.write().await;
        let key = (user_id.to_string(), room_id.to_string(), txn_id.to_string());
        if dedup.contains_key(&key) {
            return Ok(false);
        }
        dedup.insert(key, event_id.to_string());
        Ok(true)
    }

    async fn record_event_txn_in_tx(
        &self,
        _tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
        room_id: &str,
        txn_id: &str,
        event_id: &str,
    ) -> Result<bool, sqlx::Error> {
        // The in-memory store has no real transaction; recording directly
        // matches the observable behaviour of the Postgres path for tests.
        self.record_event_txn(user_id, room_id, txn_id, event_id).await
    }

    async fn mark_event_soft_failed(&self, event_id: &str) -> Result<(), sqlx::Error> {
        // B-8: soft-failed events are filtered out of read paths via
        // `WHERE soft_failed = FALSE`, so this in-memory mock simply drops the
        // event from the store to match the same logical effect.
        self.events.write().await.remove(event_id);
        Ok(())
    }

    async fn create_event_with_pdu(
        &self,
        params: crate::event::CreateEventParams,
        pdu_graph: crate::event::PduGraphFields,
        _tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<crate::event::RoomEvent, sqlx::Error> {
        let event = crate::event::RoomEvent {
            event_id: params.event_id.clone(),
            room_id: params.room_id,
            user_id: params.user_id,
            event_type: params.event_type,
            content: params.content,
            state_key: params.state_key,
            depth: pdu_graph.depth.unwrap_or(0),
            origin_server_ts: params.origin_server_ts,
            processed_ts: current_timestamp_millis(),
            not_before: 0,
            status: Some("processed".to_string()),
            origin: "self".to_string(),
            stream_ordering: Some(0),
            redacts: params.redacts,
            unsigned: None,
        };
        self.events.write().await.insert(event.event_id.clone(), event.clone());
        Ok(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::writer::EventWriter;

    fn make_event(event_id: &str, room_id: &str, ts: i64, event_type: &str) -> crate::event::RoomEvent {
        crate::event::RoomEvent {
            event_id: event_id.to_string(),
            room_id: room_id.to_string(),
            user_id: "@sender:example.com".to_string(),
            event_type: event_type.to_string(),
            content: serde_json::json!({}),
            state_key: None,
            depth: 0,
            origin_server_ts: ts,
            processed_ts: 0,
            not_before: 0,
            status: None,
            origin: String::new(),
            stream_ordering: None,
            redacts: None,
            unsigned: None,
        }
    }

    #[tokio::test]
    async fn delete_remote_events_before_dry_run_does_not_delete() {
        let store = InMemoryEventStore::new();
        let room_id = "!room:example.com";
        // Two deletable message events before the cutoff, plus one create event
        // (create events are preserved) and one event after the cutoff.
        store
            .events
            .write()
            .await
            .insert("$old1:example.com".to_string(), make_event("$old1:example.com", room_id, 1000, "m.room.message"));
        store
            .events
            .write()
            .await
            .insert("$old2:example.com".to_string(), make_event("$old2:example.com", room_id, 2000, "m.room.message"));
        store.events.write().await.insert(
            "$create:example.com".to_string(),
            make_event("$create:example.com", room_id, 500, "m.room.create"),
        );
        store.events.write().await.insert(
            "$future:example.com".to_string(),
            make_event("$future:example.com", room_id, 5000, "m.room.message"),
        );

        // dry_run=true: should return count of deletable events (2) but NOT remove them.
        let count = store
            .delete_remote_events_before(room_id, 3000, true)
            .await
            .expect("dry-run delete_remote_events_before should succeed");
        assert_eq!(count, 2, "dry-run should report 2 deletable events");

        // All events must still be present — dry-run must not mutate state.
        let remaining = store.events.read().await;
        assert_eq!(remaining.len(), 4, "dry-run must not delete any events");
        assert!(remaining.contains_key("$old1:example.com"), "old1 must still exist after dry-run");
        assert!(remaining.contains_key("$old2:example.com"), "old2 must still exist after dry-run");
        assert!(remaining.contains_key("$create:example.com"), "create event must still exist");
        assert!(remaining.contains_key("$future:example.com"), "future event must still exist");
    }

    #[tokio::test]
    async fn delete_remote_events_before_actual_delete_removes_events() {
        let store = InMemoryEventStore::new();
        let room_id = "!room:example.com";
        store
            .events
            .write()
            .await
            .insert("$old1:example.com".to_string(), make_event("$old1:example.com", room_id, 1000, "m.room.message"));
        store.events.write().await.insert(
            "$create:example.com".to_string(),
            make_event("$create:example.com", room_id, 500, "m.room.create"),
        );

        // dry_run=false: should delete the message event but preserve the create event.
        let deleted = store
            .delete_remote_events_before(room_id, 3000, false)
            .await
            .expect("delete_remote_events_before should succeed");
        assert_eq!(deleted, 1, "should delete 1 message event");

        let remaining = store.events.read().await;
        assert_eq!(remaining.len(), 1, "only the create event should remain");
        assert!(remaining.contains_key("$create:example.com"), "create event must be preserved");
    }
}
