use async_trait::async_trait;
use std::sync::Arc;

use super::models::*;

/// Write-only interface for event mutations.
#[async_trait]
pub trait EventWriter: Send + Sync {
    /// Returns a reference to the database connection pool.
    /// In-memory implementations may return `unimplemented!()`.
    fn pool(&self) -> &Arc<sqlx::PgPool>;

    /// Runs post-commit side effects for an event the caller committed itself.
    ///
    /// `create_event(..., Some(tx))` cannot run them: the row is invisible until
    /// the transaction commits. Callers that own the commit (e.g.
    /// `MessagesService::send_message`) call this once afterwards so decorators
    /// run the same side effects as on the auto-commit path.
    ///
    /// Default: no-op (plain storage has no post-commit hooks).
    async fn on_event_committed(&self, _event: &RoomEvent) {}

    // ── mutation ──────────────────────────────────────────────────────

    /// See [`create_event`].
    async fn create_event(
        &self,
        params: CreateEventParams,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error>;

    /// Graph-aware event creation with complete PDU graph fields — persists
    /// `depth` / `prev_events` / `auth_events` (the JSONB columns are the DAG's
    /// single source of truth since STO-34a).
    ///
    /// See [`create_event_with_pdu`].
    async fn create_event_with_pdu(
        &self,
        params: CreateEventParams,
        pdu_graph: PduGraphFields,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error>;

    /// See [`update_event_signatures_and_hashes`].
    async fn update_event_signatures_and_hashes(
        &self,
        event_id: &str,
        signatures: &serde_json::Value,
        hashes: &serde_json::Value,
    ) -> Result<(), sqlx::Error>;

    /// See [`update_event_unsigned`].
    async fn update_event_unsigned(&self, event_id: &str, unsigned: &serde_json::Value) -> Result<(), sqlx::Error>;

    /// See [`redact_event_content`].
    ///
    /// `redaction_event_id` is the id of the `m.room.redaction` event that
    /// caused this redaction — a self-referential FK to `events.event_id`
    /// (`fk_events_redacted_by`), **not** a user id. It is `None` when the
    /// redaction has no causing event (a server/operator action).
    ///
    /// `room_id` is the room the redaction was authorized in and scopes the
    /// write, so a target event id from another room is never redacted.
    async fn redact_event_content(
        &self,
        event_id: &str,
        room_id: &str,
        redaction_event_id: Option<&str>,
    ) -> Result<(), sqlx::Error>;

    // ── mutation: graph / signatures / reports ─────────────────────────

    // reason: `create_event_with_graph` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    /// See [`create_event_with_graph`].
    async fn create_event_with_graph(
        &self,
        params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error>;

    /// See [`create_outlier_event`]: keeps the origin's graph columns verbatim
    /// for events whose parents this server does not hold (inbound federation
    /// invite to an unhosted room). Since STO-34a it shares the same write path
    /// as [`Self::create_event_with_pdu`]; the method name still expresses intent.
    // reason: `create_outlier_event` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    async fn create_outlier_event(
        &self,
        params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error>;

    // reason: `save_event_signature` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    /// See [`save_event_signature`].
    async fn save_event_signature(
        &self,
        event_id: &str,
        user_id: &str,
        device_id: &str,
        signature: &str,
        key_id: &str,
        created_ts: i64,
    ) -> Result<(), sqlx::Error>;

    /// See [`report_event`].
    async fn report_event(
        &self,
        event_id: &str,
        room_id: &str,
        reported_user_id: &str,
        reporter_user_id: &str,
        reason: Option<&str>,
        score: i32,
    ) -> Result<i64, sqlx::Error>;

    // ── ephemeral mutations ─────────────────────────────────────────────

    /// See [`add_ephemeral_event`].
    async fn add_ephemeral_event(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        content: &serde_json::Value,
        stream_id: i64,
    ) -> Result<(), sqlx::Error>;

    // reason: `upsert_ephemeral_event` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
    /// See [`upsert_ephemeral_event`].
    async fn upsert_ephemeral_event(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        content: &serde_json::Value,
        stream_id: i64,
        created_ts: i64,
        expires_at: Option<i64>,
    ) -> Result<(), sqlx::Error>;

    /// See [`delete_ephemeral_event`].
    async fn delete_ephemeral_event(&self, room_id: &str, event_type: &str, user_id: &str) -> Result<(), sqlx::Error>;

    // ── encryption / retention ─────────────────────────────────────────────

    /// See [`delete_remote_events_before`].
    async fn delete_remote_events_before(
        &self,
        room_id: &str,
        timestamp: i64,
        dry_run: bool,
    ) -> Result<u64, sqlx::Error>;

    /// See [`upsert_power_levels_event`].
    async fn upsert_power_levels_event(
        &self,
        event_id: &str,
        room_id: &str,
        user_id: &str,
        content: serde_json::Value,
        origin_server_ts: i64,
        sender: &str,
    ) -> Result<(), sqlx::Error>;

    /// ISSUE-03: durably record `txn_id → event_id`. Returns `true` when
    /// inserted, `false` when the `(user_id, room_id, txn_id)` triple was
    /// already taken (caller must resolve the winner via the reader).
    async fn record_event_txn(
        &self,
        user_id: &str,
        room_id: &str,
        txn_id: &str,
        event_id: &str,
    ) -> Result<bool, sqlx::Error>;

    /// A4: same as [`Self::record_event_txn`] but enlists in `tx`, so the dedup
    /// marker commits atomically with the event it references.
    async fn record_event_txn_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
        room_id: &str,
        txn_id: &str,
        event_id: &str,
    ) -> Result<bool, sqlx::Error>;

    /// B-8: mark a losing duplicate event as soft-failed instead of physically
    /// deleting it.  Replaces the prior `delete_event_by_id` path.
    async fn mark_event_soft_failed(&self, event_id: &str) -> Result<(), sqlx::Error>;
}

// ── EventWriter delegation impl for Postgres EventStorage ───────────────

#[async_trait]
impl crate::event::writer::EventWriter for super::EventStorage {
    fn pool(&self) -> &Arc<sqlx::PgPool> {
        &self.pool
    }

    async fn create_event(
        &self,
        params: CreateEventParams,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        self.create_event(params, tx).await
    }

    async fn create_event_with_pdu(
        &self,
        params: CreateEventParams,
        pdu_graph: PduGraphFields,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        self.create_event_with_pdu(params, pdu_graph, tx).await
    }

    async fn update_event_signatures_and_hashes(
        &self,
        event_id: &str,
        signatures: &serde_json::Value,
        hashes: &serde_json::Value,
    ) -> Result<(), sqlx::Error> {
        self.update_event_signatures_and_hashes(event_id, signatures, hashes).await
    }

    async fn update_event_unsigned(&self, event_id: &str, unsigned: &serde_json::Value) -> Result<(), sqlx::Error> {
        self.update_event_unsigned(event_id, unsigned).await
    }

    async fn redact_event_content(
        &self,
        event_id: &str,
        room_id: &str,
        redaction_event_id: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        self.redact_event_content(event_id, room_id, redaction_event_id).await
    }

    async fn create_event_with_graph(
        &self,
        params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        self.create_event_with_graph(params, prev_events, auth_events, depth, tx).await
    }

    async fn create_outlier_event(
        &self,
        params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        self.create_outlier_event(params, prev_events, auth_events, depth, tx).await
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
        self.save_event_signature(event_id, user_id, device_id, signature, key_id, created_ts).await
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
        self.report_event(event_id, room_id, reported_user_id, reporter_user_id, reason, score).await
    }

    async fn add_ephemeral_event(
        &self,
        room_id: &str,
        user_id: &str,
        event_type: &str,
        content: &serde_json::Value,
        stream_id: i64,
    ) -> Result<(), sqlx::Error> {
        self.add_ephemeral_event(room_id, user_id, event_type, content, stream_id).await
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
        self.upsert_ephemeral_event(room_id, user_id, event_type, content, stream_id, created_ts, expires_at).await
    }

    async fn delete_ephemeral_event(&self, room_id: &str, event_type: &str, user_id: &str) -> Result<(), sqlx::Error> {
        self.delete_ephemeral_event(room_id, event_type, user_id).await
    }

    async fn delete_remote_events_before(
        &self,
        room_id: &str,
        timestamp: i64,
        dry_run: bool,
    ) -> Result<u64, sqlx::Error> {
        self.delete_remote_events_before(room_id, timestamp, dry_run).await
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
        self.upsert_power_levels_event(event_id, room_id, user_id, content, origin_server_ts, sender).await
    }

    async fn record_event_txn(
        &self,
        user_id: &str,
        room_id: &str,
        txn_id: &str,
        event_id: &str,
    ) -> Result<bool, sqlx::Error> {
        self.record_event_txn(user_id, room_id, txn_id, event_id).await
    }

    async fn record_event_txn_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user_id: &str,
        room_id: &str,
        txn_id: &str,
        event_id: &str,
    ) -> Result<bool, sqlx::Error> {
        self.record_event_txn_in_tx(tx, user_id, room_id, txn_id, event_id).await
    }

    async fn mark_event_soft_failed(&self, event_id: &str) -> Result<(), sqlx::Error> {
        self.mark_event_soft_failed(event_id).await
    }
}
