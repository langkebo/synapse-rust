//! The write-path decorator that persists resolved graph metadata.

use super::*;

/// Decorates an [`EventWriter`] so that locally-produced events are persisted
/// with their DAG metadata.
///
/// `create_event` resolves the graph fields and delegates to the inner writer's
/// `create_event_with_graph`; every other method is a straight pass-through, and
/// `create_event_with_graph` itself is **not** re-resolved — callers of that
/// method (inbound federation, backfill, room creation) already hold the
/// origin/known graph data and must stay byte-faithful to it.
pub struct GraphMetadataWriter {
    inner: Arc<dyn EventWriter>,
    resolver: Arc<GraphMetadataResolver>,
    server_name: String,
}

impl GraphMetadataWriter {
    /// Wraps `inner`, resolving graph metadata through `resolver`.
    ///
    /// `server_name` is this server's Matrix name — the PDU's `origin`, which
    /// participates in the event ID for room versions that still protect it.
    pub fn new(inner: Arc<dyn EventWriter>, resolver: Arc<GraphMetadataResolver>, server_name: String) -> Self {
        Self { inner, resolver, server_name }
    }

    /// U-13 step 2: replace the caller's placeholder ID with the reference-hash
    /// ID for v3+ (v1/v2 keep their server-assigned ID).
    ///
    /// Returns the params carrying the final ID. `hashes` are *not* written
    /// here: the broadcast path (`federation_broadcast::sign_and_broadcast_event`)
    /// computes and persists them, and both paths assemble the PDU with the same
    /// function (`synapse_common::pdu::build_pdu`), so the value it stores is the
    /// one this ID was derived from. The ID itself must be final *before* the row
    /// is inserted — a caller can hand it to a client in the same request.
    fn finalize_event_id(
        &self,
        mut params: CreateEventParams,
        room_version: &str,
        depth: i64,
        prev_events: &[String],
        auth_events: &[String],
    ) -> Result<CreateEventParams, sqlx::Error> {
        let parts = synapse_common::pdu::PduParts {
            room_version,
            event_id: Some(params.event_id.as_str()),
            room_id: &params.room_id,
            sender: &params.user_id,
            event_type: &params.event_type,
            content: &params.content,
            state_key: params.state_key.as_deref(),
            origin_server_ts: params.origin_server_ts,
            origin: &self.server_name,
            depth,
            prev_events,
            auth_events,
            redacts: params.redacts.as_deref(),
        };

        let finalized = synapse_federation::event_finalize::finalize_local_pdu(&parts)
            .map_err(|error| sqlx::Error::Protocol(format!("failed to finalize event id: {error}")))?;
        params.event_id = finalized.event_id;
        Ok(params)
    }
}

impl std::fmt::Debug for GraphMetadataWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphMetadataWriter").finish_non_exhaustive()
    }
}

#[async_trait]
impl EventWriter for GraphMetadataWriter {
    fn pool(&self) -> &Arc<sqlx::PgPool> {
        self.inner.pool()
    }

    /// 必须透传：本类型是 `EventWriter` 的装饰器，外层（room messaging 的
    /// post-commit fan-out）调用的就是这个方法。默认实现是 no-op，漏掉转发会
    /// 让 [`super::notifying_event_writer::NotifyingEventWriter`] 的提交后通知
    /// 记录静默失效（D16：本地消息进不了 `/notifications`）。
    async fn on_event_committed(&self, event: &RoomEvent) {
        self.inner.on_event_committed(event).await;
    }

    async fn create_event(
        &self,
        params: CreateEventParams,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        let Some(tx) = tx else {
            // Auto-commit: resolution sees every committed row, so the graph
            // fields and the identity are both derived here.
            let graph = self.resolver.resolve(&params).await?;
            let params = self.finalize_event_id(
                params,
                &graph.room_version,
                graph.depth,
                &graph.prev_events,
                &graph.auth_events,
            )?;
            return self
                .inner
                .create_event_with_graph(params, &graph.prev_events, &graph.auth_events, graph.depth, None)
                .await;
        };

        // Caller transaction, no supplied graph fields: resolution would read
        // committed state and could not see this transaction's own rows, so the
        // graph fields would be wrong. Derive-or-refuse applies to the identity
        // only: a version whose ID must be derived (v3+) cannot be finalized
        // here, so refuse instead of persisting the caller's placeholder.
        let room_version = self.resolver.room_version_in_tx(&params.room_id, tx).await?;
        match room_version.as_deref() {
            Some(version) if synapse_common::event_id::uses_reference_hash_event_id(version) => {
                Err(sqlx::Error::Protocol(format!(
                    "create_event inside a caller transaction cannot derive the v{version} reference-hash event id; \
                     supply depth/prev_events/auth_events through create_event_with_pdu"
                )))
            }
            // v1/v2 (and any version whose identity is a carried ID): the
            // caller's value is already final, so the plain write is correct.
            Some(_) => self.inner.create_event(params, Some(tx)).await,
            None => Err(sqlx::Error::Protocol(format!(
                "room {} has no room version; refusing to write an event whose identity cannot be finalized",
                params.room_id
            ))),
        }
    }

    async fn create_event_with_pdu(
        &self,
        params: CreateEventParams,
        pdu_graph: synapse_storage::PduGraphFields,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        // The caller supplies the complete graph fields, so the ID can be
        // derived here exactly as on the resolved path — in *every* context. The
        // room version is the one read the identity still needs, and it is taken
        // through the caller's transaction when there is one so that a
        // transaction which created the room sees its own row.
        let (Some(depth), Some(prev_events), Some(auth_events)) =
            (pdu_graph.depth, pdu_graph.prev_events.clone(), pdu_graph.auth_events.clone())
        else {
            return Err(sqlx::Error::Protocol(
                "create_event_with_pdu requires depth/prev_events/auth_events to derive a v3+ event id".to_string(),
            ));
        };

        let mut tx = tx;
        let room_version = match tx.as_deref_mut() {
            Some(tx) => self.resolver.room_version_in_tx(&params.room_id, tx).await?,
            None => self.resolver.room_version(&params.room_id).await?,
        }
        .unwrap_or_else(|| create_event_room_version(&params));

        let params = self.finalize_event_id(params, &room_version, depth, &prev_events, &auth_events)?;
        self.inner.create_event_with_pdu(params, pdu_graph, tx).await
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
        // Already carries graph data: re-resolving would overwrite the origin's
        // values with ours.
        self.inner.create_event_with_graph(params, prev_events, auth_events, depth, tx).await
    }

    async fn create_outlier_event(
        &self,
        params: CreateEventParams,
        prev_events: &[String],
        auth_events: &[String],
        depth: i64,
        tx: Option<&mut sqlx::Transaction<'_, sqlx::Postgres>>,
    ) -> Result<RoomEvent, sqlx::Error> {
        // Same reasoning as `create_event_with_graph`, plus one more: the
        // event id belongs to the *origin* server, so re-deriving it here would
        // both overwrite the origin's graph values and substitute our local
        // reference hash for theirs.
        self.inner.create_outlier_event(params, prev_events, auth_events, depth, tx).await
    }

    // reason: `save_event_signature` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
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
        self.inner.add_ephemeral_event(room_id, user_id, event_type, content, stream_id).await
    }

    // reason: `upsert_ephemeral_event` 是协议/存储字段的直传签名：参数逐个来自调用点，打包成结构体只会把同一份字段列表抄两遍
    #[allow(clippy::too_many_arguments)]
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
            .await
    }

    async fn delete_ephemeral_event(&self, room_id: &str, event_type: &str, user_id: &str) -> Result<(), sqlx::Error> {
        self.inner.delete_ephemeral_event(room_id, event_type, user_id).await
    }

    async fn delete_remote_events_before(
        &self,
        room_id: &str,
        timestamp: i64,
        dry_run: bool,
    ) -> Result<u64, sqlx::Error> {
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
        self.inner.upsert_power_levels_event(event_id, room_id, user_id, content, origin_server_ts, sender).await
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
