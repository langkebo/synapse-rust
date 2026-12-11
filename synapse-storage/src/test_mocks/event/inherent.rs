use super::*;

impl InMemoryEventStore {
    /// See [`new`].
    pub fn new() -> Self {
        // Lazily-built pool pointed at a refused address, built only so that
        // `event_writer.pool()` hands callers a handle they can `begin()` on.
        // The acquire timeout is load-bearing: sqlx retries a refused connect
        // until `acquire_timeout`, whose 30s default made in-memory moderation
        // tests take 30–90s each. Pinned by `placeholder_pool_tests`.
        //
        // min_connections(0) prevents `connect_lazy` from spawning maintenance
        // tasks (heartbeat/idle-timeout) that need a Tokio runtime, so the mock
        // works from both `#[test]` and `#[tokio::test]`.
        // connect_lazy only errors on URL parse failure and the literal is
        // valid; the expect/unwrap allowance matches the rest of this file.
        #[allow(clippy::expect_used, clippy::unwrap_used)]
        let pool = sqlx::postgres::PgPoolOptions::new()
            .min_connections(0)
            .max_connections(1)
            .max_lifetime(None)
            .idle_timeout(None)
            .acquire_timeout(std::time::Duration::from_millis(100))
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
        Ok(found.map(|e| to_state_event(&e)))
    }

    /// See [`get_state_events_by_type`].
    pub async fn get_state_events_by_type(
        &self,
        room_id: &str,
        event_type: &str,
    ) -> Result<Vec<crate::event::StateEvent>, String> {
        let events = self.events.read().await;
        Ok(latest_state_events(&events, |e| e.room_id == room_id && e.event_type == event_type))
    }

    /// See [`get_state_events_at_or_before`].
    pub async fn get_state_events_at_or_before(
        &self,
        room_id: &str,
        origin_server_ts: i64,
    ) -> Result<Vec<crate::event::StateEvent>, String> {
        let events = self.events.read().await;
        Ok(latest_state_events(&events, |e| e.room_id == room_id && e.origin_server_ts <= origin_server_ts))
    }

    /// See [`seed_events`].
    pub async fn seed_events(&self, events: Vec<crate::event::RoomEvent>) {
        let mut store = self.events.write().await;
        for event in events {
            store.insert(event.event_id.clone(), event);
        }
    }
}
