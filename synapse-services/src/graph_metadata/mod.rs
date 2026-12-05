//! Graph-metadata resolution and the write-path decoration that persists it.
//!
//! # The defect this closes
//!
//! Locally-produced events were written by `EventStorage::create_event`, whose
//! INSERT has no `depth` / `prev_events` / `auth_events` columns. The federation
//! PDU projector (`synapse-web/src/routes/federation/pdu.rs`) classifies such a
//! row as `MissingGraphMetadata` and **refuses to sign it** — a peer joining one
//! of our rooms received unsigned state it could not verify, and our outbound
//! `/send` PDUs lacked two mandatory keys.
//!
//! # Where this runs
//!
//! Every service persists room events through `Arc<dyn EventWriter>`
//! (see `notifying_event_writer`'s module docs), and that trait object is
//! assembled in exactly one place (`wiring/rooms.rs`). Decorating it there
//! covers messaging, membership, moderation, lifecycle and backfill without
//! touching a single call site.
//!
//! # Transactions
//!
//! Resolution reads the *committed* room state and extremities through
//! [`GraphMetadataSource`]. Inside a caller-managed transaction those reads
//! cannot see the caller's uncommitted rows, so resolving there would silently
//! produce **wrong** graph data (an incomplete `auth_events`, or
//! `prev_events: []` for an event that is not the DAG root) — exactly the
//! fabrication `pdu.rs` documents as actively harmful. This decorator therefore
//! never resolves the graph fields on the caller-transaction path; a
//! transactional writer must supply them itself, through
//! [`EventWriter::create_event_with_pdu`] (or
//! [`EventWriter::create_event_with_graph`] when the values must stay
//! byte-faithful to an origin server).
//!
//! Event **identity**, however, is owned here on every path. When the caller
//! supplies the graph fields (`create_event_with_pdu`) the only read the
//! identity still needs is the room version, and that read is performed
//! **through the caller's transaction** when there is one
//! ([`GraphMetadataSource::room_version_in_tx`]): a transaction that created the
//! room sees its own row, one that did not sees the committed row, and no
//! context is silently skipped. The v3+ reference hash is therefore computed
//! *before* the row is inserted, so the caller can hand the ID to a client in
//! the same request (decision §4.1).
//!
//! A transactional caller that resolves instead of supplying — i.e.
//! [`EventWriter::create_event`] with a transaction — cannot be served a final
//! v3+ identity, so it is **refused** rather than handed a placeholder to
//! persist. v1/v2 (and any version whose identity is a carried server-assigned
//! ID) pass through, because the caller's value is already final there. The only
//! production transactional local write is `MessagingService::send_message`
//! (DB-03-a), which writes just the event row and its relation index and goes
//! through `create_event_with_pdu`; room creation
//! (`LifecycleService::write_creation_event`) does too — it re-points its
//! `CreationGraph` at the ID this path returns, so the next creation event's
//! `prev_events` names the row that exists.
//!
//! # Failure policy
//!
//! Fail-closed. If the room version cannot be read, or a referenced `prev_event`
//! is missing, the write is rejected instead of being persisted with fabricated
//! graph fields. A missing room version means we cannot even pick the right
//! `auth_events` selection rules, and a `depth: 0` row makes peers file the
//! event as a DAG root. `create_event_with_pdu` additionally rejects an
//! incomplete [`synapse_storage::PduGraphFields`] instead of manufacturing the
//! absent fields.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use synapse_storage::event::{CreateEventParams, EventStorage, EventWriter, RoomEvent, StateEvent};
use synapse_storage::room::RoomStoreApi;

use crate::room::state::auth_events::{select_auth_events, AuthStateSnapshot};

mod resolver;
mod writer;

pub use resolver::GraphMetadataResolver;
pub use writer::GraphMetadataWriter;

/// How many forward extremities a new event references.
///
/// Matches the limit `sign_and_broadcast_event` already used when it built the
/// outbound PDU from a fresh query.
pub const FORWARD_EXTREMITY_LIMIT: i64 = 10;

/// The room version a newly-created room is being created *as*.
///
/// A create event establishes the version, so it comes from the event content;
/// when the caller states none, this server's own default is the decision (not a
/// guess about a remote room).
pub fn create_event_room_version(params: &CreateEventParams) -> String {
    params
        .content
        .get("room_version")
        .and_then(|value| value.as_str())
        .unwrap_or(synapse_common::room_versions::DEFAULT_ROOM_VERSION)
        .to_string()
}

/// The committed-state reads graph resolution needs.
///
/// Deliberately narrower than [`EventReader`]: three reads with fixed semantics
/// (real forward extremities, parent depths, current state) plus the room
/// version. That keeps the resolver testable against exact values instead of
/// against a mock's approximation of "latest events", and it documents the
/// contract each read has to honour.
#[async_trait]
pub trait GraphMetadataSource: Send + Sync {
    /// The room's current forward extremities, most recent first.
    async fn forward_extremities(&self, room_id: &str, limit: i64) -> Result<Vec<String>, sqlx::Error>;

    /// `event_id -> depth` for the requested events. Missing ids are omitted.
    async fn event_depths(&self, event_ids: &[String]) -> Result<HashMap<String, i64>, sqlx::Error>;

    /// The room's current state (one row per `(type, state_key)`).
    async fn state_events(&self, room_id: &str) -> Result<Vec<StateEvent>, sqlx::Error>;

    /// The room's version, if the room exists.
    async fn room_version(&self, room_id: &str) -> Result<Option<String>, sqlx::Error>;

    /// The room's version, read **through the caller's transaction**.
    ///
    /// Same contract as [`GraphMetadataSource::room_version`], except the read
    /// must run on `tx`'s own connection so that a caller which created the room
    /// inside the same transaction still sees it. Implementations with no
    /// transaction-aware read have no better answer and must say so by
    /// implementing this explicitly — silently falling back to the committed
    /// read is the blind spot this method exists to close.
    async fn room_version_in_tx(
        &self,
        room_id: &str,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<Option<String>, sqlx::Error>;
}

/// [`GraphMetadataSource`] over Postgres `EventStorage` and the room store.
///
/// Holds the concrete storage type rather than `Arc<dyn EventReader>`: the
/// extremity read is a DAG query (`events.prev_events`), not one of the reader trait's
/// "latest events" reads, and the two must not be confused — the trait's
/// timestamp-ordered read would report an *ancestor* as a tip and put it in
/// `prev_events`.
pub struct StorageGraphMetadataSource {
    events: Arc<EventStorage>,
    rooms: Arc<dyn RoomStoreApi>,
}

impl StorageGraphMetadataSource {
    /// Builds the source over the storage readers.
    pub fn new(events: Arc<EventStorage>, rooms: Arc<dyn RoomStoreApi>) -> Self {
        Self { events, rooms }
    }
}

#[async_trait]
impl GraphMetadataSource for StorageGraphMetadataSource {
    async fn forward_extremities(&self, room_id: &str, limit: i64) -> Result<Vec<String>, sqlx::Error> {
        self.events.get_forward_extremities_in_room(room_id, limit).await
    }

    async fn event_depths(&self, event_ids: &[String]) -> Result<HashMap<String, i64>, sqlx::Error> {
        let events = self.events.get_events_map(event_ids).await?;
        Ok(events.into_iter().map(|(event_id, event)| (event_id, event.depth)).collect())
    }

    async fn state_events(&self, room_id: &str) -> Result<Vec<StateEvent>, sqlx::Error> {
        self.events.get_state_events(room_id).await
    }

    async fn room_version(&self, room_id: &str) -> Result<Option<String>, sqlx::Error> {
        self.rooms.get_room_version_only(room_id).await
    }

    async fn room_version_in_tx(
        &self,
        room_id: &str,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<Option<String>, sqlx::Error> {
        // Byte-identical SQL text to `RoomStorage::get_room_version_only`, so it
        // reuses the same `.sqlx` offline entry (the macro cache keys on the
        // query string); only the connection differs.
        Ok(sqlx::query_scalar!(r#"SELECT room_version AS "room_version!" FROM rooms WHERE room_id = $1"#, room_id)
            .fetch_optional(&mut **tx)
            .await?)
    }
}

/// The graph fields a v3+ PDU requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventGraphMetadata {
    /// The room version the PDU must be shaped for. v1/v2 carry `event_id` as a
    /// PDU field; v3+ derive the ID from the reference hash and omit it.
    pub room_version: String,
    /// `prev_events` — the room's forward extremities at creation time.
    pub prev_events: Vec<String>,
    /// `auth_events` — the state events that authorise the sender.
    pub auth_events: Vec<String>,
    /// `depth` — one greater than the deepest `prev_event`.
    pub depth: i64,
}

impl EventGraphMetadata {
    /// The DAG-root projection: `m.room.create` has no parents and no auth
    /// events, and sits at depth 1.
    pub fn root(room_version: &str) -> Self {
        Self { room_version: room_version.to_string(), prev_events: Vec::new(), auth_events: Vec::new(), depth: 1 }
    }
}

/// Why graph metadata could not be resolved.
///
/// Every variant is a "refuse to write" condition: none has a safe fallback,
/// because substituting `[]` / `0` would misrepresent the event's position in
/// the room DAG.
#[derive(Debug, thiserror::Error)]
pub enum GraphMetadataError {
    /// The room has no row (or no `room_version`) — we cannot select auth events.
    #[error("room {room_id} has no room_version; refusing to guess auth_events")]
    UnknownRoomVersion {
        /// The room whose version is missing.
        room_id: String,
    },
    /// A non-create event in a room with no forward extremities.
    #[error("room {room_id} has no forward extremities; refusing to fabricate a DAG root")]
    NoForwardExtremities {
        /// The room with no extremities.
        room_id: String,
    },
    /// A `prev_event` referenced by the room's extremities is not readable.
    #[error("prev_event {event_id} is missing from storage; refusing to fabricate depth")]
    MissingPrevEvent {
        /// The unreadable parent event.
        event_id: String,
    },
    /// A read failed.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

impl From<GraphMetadataError> for sqlx::Error {
    fn from(error: GraphMetadataError) -> Self {
        match error {
            GraphMetadataError::Database(error) => error,
            refusal => sqlx::Error::Protocol(refusal.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use synapse_common::current_timestamp_millis;
    use synapse_storage::test_mocks::event::InMemoryEventStore;

    const ROOM: &str = "!r:example.com";
    const ALICE: &str = "@alice:example.com";

    /// A controllable committed-state source: no mock approximation of
    /// "latest events" is involved, so expectations are exact.
    struct FakeSource {
        version: Option<String>,
        extremities: Vec<String>,
        depths: HashMap<String, i64>,
        state: Vec<StateEvent>,
    }

    impl FakeSource {
        fn room(version: &str, extremities: &[(&str, i64)]) -> Self {
            Self {
                version: Some(version.to_string()),
                extremities: extremities.iter().map(|(id, _)| id.to_string()).collect(),
                depths: extremities.iter().map(|(id, depth)| (id.to_string(), *depth)).collect(),
                state: vec![
                    state_event("$create", "m.room.create", ""),
                    state_event("$pl", "m.room.power_levels", ""),
                    state_event("$alice-member", "m.room.member", ALICE),
                ],
            }
        }
    }

    fn state_event(event_id: &str, event_type: &str, state_key: &str) -> StateEvent {
        StateEvent {
            event_id: event_id.to_string(),
            room_id: ROOM.to_string(),
            sender: ALICE.to_string(),
            event_type: Some(event_type.to_string()),
            content: json!({}),
            state_key: Some(state_key.to_string()),
            unsigned: None,
            is_redacted: Some(false),
            origin_server_ts: 1_000,
            depth: None,
            processed_ts: None,
            not_before: None,
            status: None,
            origin: None,
            user_id: None,
            stream_ordering: None,
            prev_events: None,
            auth_events: None,
            signatures: None,
            hashes: None,
        }
    }

    #[async_trait]
    impl GraphMetadataSource for FakeSource {
        async fn forward_extremities(&self, _room_id: &str, limit: i64) -> Result<Vec<String>, sqlx::Error> {
            Ok(self.extremities.iter().take(limit as usize).cloned().collect())
        }

        async fn event_depths(&self, event_ids: &[String]) -> Result<HashMap<String, i64>, sqlx::Error> {
            Ok(event_ids.iter().filter_map(|id| self.depths.get(id).map(|d| (id.clone(), *d))).collect())
        }

        async fn state_events(&self, _room_id: &str) -> Result<Vec<StateEvent>, sqlx::Error> {
            Ok(self.state.clone())
        }

        async fn room_version(&self, _room_id: &str) -> Result<Option<String>, sqlx::Error> {
            Ok(self.version.clone())
        }

        async fn room_version_in_tx(
            &self,
            _room_id: &str,
            _tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        ) -> Result<Option<String>, sqlx::Error> {
            // The fake has no transaction; its committed view is all there is.
            Ok(self.version.clone())
        }
    }

    fn params(event_type: &str, state_key: Option<&str>, content: serde_json::Value) -> CreateEventParams {
        CreateEventParams {
            event_id: format!("$new-{}:example.com", current_timestamp_millis()),
            room_id: ROOM.to_string(),
            user_id: ALICE.to_string(),
            event_type: event_type.to_string(),
            content,
            state_key: state_key.map(str::to_string),
            origin_server_ts: current_timestamp_millis(),
            redacts: None,
        }
    }

    fn resolver(source: FakeSource) -> GraphMetadataResolver {
        GraphMetadataResolver::new(Arc::new(source))
    }

    #[tokio::test]
    async fn create_event_resolves_to_the_dag_root() {
        let graph = resolver(FakeSource::room("11", &[("$e2", 7)]))
            .resolve(&params("m.room.create", Some(""), json!({"room_version": "11"})))
            .await
            .expect("resolve");
        assert_eq!(graph, EventGraphMetadata::root("11"));
    }

    #[tokio::test]
    async fn message_resolves_prev_depth_and_auth_events() {
        let graph = resolver(FakeSource::room("11", &[("$e2", 7), ("$e1", 5)]))
            .resolve(&params("m.room.message", None, json!({"body": "hi", "msgtype": "m.text"})))
            .await
            .expect("resolve");

        assert_eq!(graph.prev_events, vec!["$e2".to_string(), "$e1".to_string()]);
        assert_eq!(graph.depth, 8, "depth must be 1 + max(parent depth)");
        assert_eq!(graph.auth_events, vec!["$create".to_string(), "$alice-member".to_string(), "$pl".to_string()]);
    }

    #[tokio::test]
    async fn the_event_being_written_is_never_its_own_parent() {
        let graph = resolver(FakeSource::room("11", &[("$new-depth", 3), ("$e1", 5)]))
            .resolve(&{
                let mut params = params("m.room.message", None, json!({}));
                // A retry of an already-persisted write must not create a self-loop.
                params.event_id = "$new-depth".to_string();
                params
            })
            .await
            .expect("resolve");
        assert_eq!(graph.prev_events, vec!["$e1".to_string()]);
        assert_eq!(graph.depth, 6);
    }

    #[tokio::test]
    async fn unknown_room_version_fails_closed() {
        let mut source = FakeSource::room("11", &[("$e1", 5)]);
        source.version = None;
        let error =
            resolver(source).resolve(&params("m.room.message", None, json!({}))).await.expect_err("must refuse");
        assert!(matches!(error, GraphMetadataError::UnknownRoomVersion { .. }), "unexpected error: {error:?}");
    }

    #[tokio::test]
    async fn no_forward_extremities_fails_closed() {
        let error = resolver(FakeSource::room("11", &[]))
            .resolve(&params("m.room.message", None, json!({})))
            .await
            .expect_err("must refuse: no extremities to point at");
        assert!(matches!(error, GraphMetadataError::NoForwardExtremities { .. }), "unexpected error: {error:?}");
    }

    #[tokio::test]
    async fn unreadable_parent_fails_closed() {
        let mut source = FakeSource::room("11", &[("$e1", 5)]);
        source.depths.clear(); // extremity listed but its row is unreadable
        let error =
            resolver(source).resolve(&params("m.room.message", None, json!({}))).await.expect_err("must refuse");
        assert!(matches!(error, GraphMetadataError::MissingPrevEvent { .. }), "unexpected error: {error:?}");
    }

    /// The decorator must route `create_event` through the *graph* write: the
    /// in-memory writer stamps `status: Some("processed")` / `depth: 0` on the
    /// plain path, so a resolved depth proves the graph path was taken.
    #[tokio::test]
    async fn decorator_persists_resolved_graph_metadata() {
        let inner: Arc<dyn EventWriter> = Arc::new(InMemoryEventStore::new());
        let decorated: Arc<dyn EventWriter> = Arc::new(GraphMetadataWriter::new(
            inner,
            Arc::new(resolver(FakeSource::room("11", &[("$e1", 7)]))),
            "example.com".to_string(),
        ));

        let written = decorated
            .create_event(params("m.room.message", None, json!({"body": "hi", "msgtype": "m.text"})), None)
            .await
            .expect("write through the decorator");

        assert_eq!(written.depth, 8, "resolved depth must reach storage, got {}", written.depth);
        assert_eq!(written.status, None, "the plain create_event path would have stamped status=processed");
    }

    /// U-13 step 2 (acceptance items 4 and 6): the auto-commit write path assigns
    /// the **reference-hash** ID for v3+ — and that ID must equal what a peer
    /// recomputes from the PDU we later emit — while v1/v2 use a **legacy
    /// server-assigned** ID instead.
    ///
    /// ⚠️ v1/v2 的两种输入**必须分开验**（2026-09-30 C75 修正：本用例原先只断言
    /// "占位符被原样保留"，与实现/契约都不符）：
    /// · 传进来的 id 是**真**的服务端分配 id ⇒ 原样保留；
    /// · 传进来的是**占位符**（`$placeholder…`）⇒ 必须**重新生成**合法的 legacy id
    ///   （`$<millis>$<rand>:<origin>`）—— 否则会把 `$placeholder-N:example.com` 持久化并回给客户端。
    /// 契约来源：`synapse_federation::event_finalize::finalize_local_pdu` 的 v1/v2 分支 +
    /// 它自己的用例 `v1_and_v2_keep_the_server_assigned_id`（同一提交内）。
    #[tokio::test]
    async fn decorator_assigns_the_reference_hash_event_id_for_v3_plus() {
        for (version, replaces_placeholder) in
            [("12", true), ("11", true), ("10", true), ("4", true), ("2", false), ("1", false)]
        {
            let inner: Arc<dyn EventWriter> = Arc::new(InMemoryEventStore::new());
            let decorated: Arc<dyn EventWriter> = Arc::new(GraphMetadataWriter::new(
                inner,
                Arc::new(resolver(FakeSource::room(version, &[("$e1", 7)]))),
                "example.com".to_string(),
            ));

            let placeholder = format!("$placeholder-{version}:example.com");
            let mut request = params("m.room.message", None, json!({"body": "hi", "msgtype": "m.text"}));
            request.event_id = placeholder.clone();

            let written = decorated.create_event(request.clone(), None).await.expect("write");

            if !replaces_placeholder {
                // v1/v2：占位符必须被替换成 **legacy** 服务端分配 id（带 `:origin` 后缀）
                assert_ne!(
                    written.event_id, placeholder,
                    "v{version}: a placeholder must be replaced by a generated legacy id, not persisted"
                );
                assert!(written.event_id.starts_with('$'), "v{version}: legacy id must start with $");
                assert!(
                    written.event_id.contains(':'),
                    "v{version}: legacy (v1/v2) ids carry the origin suffix: {}",
                    written.event_id
                );
                assert!(
                    !written.event_id.contains("$placeholder"),
                    "v{version}: the generated id must not carry the placeholder marker: {}",
                    written.event_id
                );

                // 同一契约的另一半：**真**的服务端分配 id 必须原样保留
                let real_id = format!("$legacy-{version}:example.com");
                let mut real_request = request.clone();
                real_request.event_id = real_id.clone();
                let preserved = decorated.create_event(real_request, None).await.expect("write");
                assert_eq!(
                    preserved.event_id, real_id,
                    "v{version}: a real server-assigned id must be preserved verbatim"
                );
                continue;
            }

            assert_ne!(written.event_id, placeholder, "v{version} must replace the placeholder");
            assert!(written.event_id.starts_with('$'));
            assert!(
                !written.event_id.contains(':'),
                "v{version}: reference-hash IDs carry no origin suffix: {}",
                written.event_id
            );

            // The receiver's view: rebuild the PDU from the room's graph plus the
            // event's own fields, and recompute the ID from it.
            let graph = resolver(FakeSource::room(version, &[("$e1", 7)])).resolve(&request).await.expect("resolve");
            let parts = synapse_common::pdu::PduParts {
                room_version: version,
                event_id: None,
                room_id: &written.room_id,
                sender: &written.user_id,
                event_type: &written.event_type,
                content: &written.content,
                state_key: written.state_key.as_deref(),
                origin_server_ts: written.origin_server_ts,
                origin: "example.com",
                depth: graph.depth,
                prev_events: &graph.prev_events,
                auth_events: &graph.auth_events,
                redacts: None,
            };
            let finalized = synapse_federation::event_finalize::finalize_local_pdu(&parts).expect("finalize");
            assert_eq!(
                written.event_id, finalized.event_id,
                "v{version}: the stored ID must equal the reference hash a peer recomputes from the emitted PDU"
            );
        }
    }

    /// `create_event_with_graph` must stay byte-faithful: the decorator may not
    /// overwrite graph data an inbound / backfill / room-creation caller supplied.
    #[tokio::test]
    async fn decorator_passes_supplied_graph_data_through() {
        let inner: Arc<dyn EventWriter> = Arc::new(InMemoryEventStore::new());
        let decorated: Arc<dyn EventWriter> = Arc::new(GraphMetadataWriter::new(
            inner,
            Arc::new(resolver(FakeSource::room("11", &[("$e1", 7)]))),
            "example.com".to_string(),
        ));

        let written = decorated
            .create_event_with_graph(
                params("m.room.message", None, json!({"body": "remote"})),
                &["$remote-prev".to_string()],
                &["$remote-auth".to_string()],
                42,
                None,
            )
            .await
            .expect("write");

        assert_eq!(written.depth, 42, "supplied depth must not be recomputed");
    }
}
