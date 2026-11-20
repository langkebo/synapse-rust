use async_trait::async_trait;
use synapse_storage::event::CreateEventParams;

use super::*;

#[async_trait]
impl EventWriter for NotifyingEventWriter {
    fn pool(&self) -> &Arc<sqlx::PgPool> {
        self.inner.pool()
    }

    /// Runs the same post-commit side effects as the auto-commit path, for a
    /// caller-owned transaction that has just committed.
    ///
    /// Nothing here fired inside `create_event(..., Some(tx))`, so the wake-up,
    /// the worker-bus publish and the notification-inbox rows are all still
    /// pending — the caller cannot skip any of them.
    async fn on_event_committed(&self, event: &RoomEvent) {
        self.after_commit(event, &event.room_id, &event.event_type, event.state_key.as_deref()).await;
    }

    async fn create_event(
        &self,
        params: CreateEventParams,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        // Capture before `params` is moved into the inner writer.
        let room_id = params.room_id.clone();
        let event_type = params.event_type.clone();
        let state_key = params.state_key.clone();
        let autocommit = tx.is_none();

        let event = self.inner.create_event(params, tx).await?;

        if autocommit {
            self.after_commit(&event, &room_id, &event_type, state_key.as_deref()).await;
        }

        Ok(event)
    }

    async fn update_event_signatures_and_hashes(
        &self,
        event_id: &str,
        signatures: &serde_json::Value,
        hashes: &serde_json::Value,
    ) -> Result<(), sqlx::Error> {
        self.inner.update_event_signatures_and_hashes(event_id, signatures, hashes).await
    }

    async fn update_event_unsigned(&self, event_id: &str, unsigned: &serde_json::Value) -> Result<(), sqlx::Error> {
        // Pure delegation: `unsigned` is not a state change, so it must not
        // invalidate the room-state cache nor wake any worker.
        self.inner.update_event_unsigned(event_id, unsigned).await
    }

    async fn redact_event_content(
        &self,
        event_id: &str,
        room_id: &str,
        redaction_event_id: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        self.inner.redact_event_content(event_id, room_id, redaction_event_id).await
    }

    async fn create_event_with_graph(
        &self,
        params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        let room_id = params.room_id.clone();
        let event_type = params.event_type.clone();
        let state_key = params.state_key.clone();
        let autocommit = tx.is_none();

        let event = self.inner.create_event_with_graph(params, prev_events, auth_events, depth, tx).await?;

        if autocommit {
            self.after_commit(&event, &room_id, &event_type, state_key.as_deref()).await;
        }

        Ok(event)
    }

    async fn create_outlier_event(
        &self,
        params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        let room_id = params.room_id.clone();
        let event_type = params.event_type.clone();
        let state_key = params.state_key.clone();
        let autocommit = tx.is_none();

        let event = self.inner.create_outlier_event(params, prev_events, auth_events, depth, tx).await?;

        if autocommit {
            // No `after_commit`: outliers are history fetched outside the room's
            // forward extremities, so they must not produce inbox rows.
            self.publish(&room_id, &event_type, state_key.as_deref());

            // Worker-mode only; `None` means the bus has no reader (see the field doc).
            if let Some(sink) = self.worker_events.as_ref() {
                sink.publish_room_event(&event).await;
            }
        }

        Ok(event)
    }

    async fn create_event_with_pdu(
        &self,
        params: CreateEventParams,
        pdu_graph: synapse_storage::event::PduGraphFields,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        let room_id = params.room_id.clone();
        let event_type = params.event_type.clone();
        let state_key = params.state_key.clone();
        let autocommit = tx.is_none();

        let event = self.inner.create_event_with_pdu(params, pdu_graph, tx).await?;

        if autocommit {
            self.after_commit(&event, &room_id, &event_type, state_key.as_deref()).await;
        }

        Ok(event)
    }

    async fn save_event_signature(
        &self,
        event_id: &str,
        user_id: &str,
        device_id: &str,
        signature: &str,
        key_id: &str,
        created_ts: i64,
    ) -> Result<(), sqlx::Error> {
        self.inner.save_event_signature(event_id, user_id, device_id, signature, key_id, created_ts).await
    }

    async fn report_event(
        &self,
        event_id: &str,
        room_id: &str,
        reported_user_id: &str,
        reporter_user_id: &str,
        reason: Option<&str>,
        score: i32,
    ) -> Result<i64, sqlx::Error> {
        // Moderation reports are not timeline events; nothing to wake for.
        self.inner.report_event(event_id, room_id, reported_user_id, reporter_user_id, reason, score).await
    }

    async fn add_ephemeral_event(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        content: &serde_json::Value,
        stream_id: i64,
    ) -> Result<(), sqlx::Error> {
        self.inner.add_ephemeral_event(room_id, user_id, event_type, content, stream_id).await?;
        // Typing and receipts are only useful while they are fresh.
        self.notifier.notify_room(room_id);
        Ok(())
    }

    async fn upsert_ephemeral_event(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        content: &serde_json::Value,
        stream_id: i64,
        created_ts: i64,
        expires_at: Option<i64>,
    ) -> Result<(), sqlx::Error> {
        self.inner
            .upsert_ephemeral_event(room_id, user_id, event_type, content, stream_id, created_ts, expires_at)
            .await?;
        self.notifier.notify_room(room_id);
        Ok(())
    }

    async fn delete_ephemeral_event(&self, room_id: &str, event_type: &str, user_id: &str) -> Result<(), sqlx::Error> {
        self.inner.delete_ephemeral_event(room_id, event_type, user_id).await?;
        // Clears the typing indicator promptly instead of letting it linger.
        self.notifier.notify_room(room_id);
        Ok(())
    }

    async fn delete_remote_events_before(
        &self,
        room_id: &str,
        timestamp: i64,
        dry_run: bool,
    ) -> Result<u64, sqlx::Error> {
        // Retention purge — see "Known gaps" in the module docs.
        self.inner.delete_remote_events_before(room_id, timestamp, dry_run).await
    }

    async fn upsert_power_levels_event(
        &self,
        event_id: &str,
        room_id: &str,
        user_id: &str,
        content: serde_json::Value,
        origin_server_ts: i64,
        sender: &str,
    ) -> Result<(), sqlx::Error> {
        self.inner.upsert_power_levels_event(event_id, room_id, user_id, content, origin_server_ts, sender).await?;
        self.notifier.notify_room(room_id);
        Ok(())
    }

    async fn record_event_txn(
        &self,
        user_id: &str,
        room_id: &str,
        txn_id: &str,
        event_id: &str,
    ) -> Result<bool, sqlx::Error> {
        self.inner.record_event_txn(user_id, room_id, txn_id, event_id).await
    }

    async fn record_event_txn_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
        room_id: &str,
        txn_id: &str,
        event_id: &str,
    ) -> Result<bool, sqlx::Error> {
        self.inner.record_event_txn_in_tx(tx, user_id, room_id, txn_id, event_id).await
    }

    async fn mark_event_soft_failed(&self, event_id: &str) -> Result<(), sqlx::Error> {
        self.inner.mark_event_soft_failed(event_id).await
    }
}
