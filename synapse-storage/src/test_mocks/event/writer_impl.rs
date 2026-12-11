use super::*;
use synapse_common::current_timestamp_millis;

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
