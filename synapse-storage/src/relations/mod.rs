use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Postgres};
use std::sync::Arc;
use synapse_common::current_timestamp_millis;

mod pagination;
mod read;
mod store_api_impl;
mod write;

pub use pagination::{encode_keyset_cursor, parse_keyset_cursor};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod db_tests;

/// The `EventRelation` struct.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct EventRelation {
    /// The `id` field.
    pub id: i64,
    /// The `room_id` field.
    pub room_id: String,
    /// The `event_id` field.
    pub event_id: String,
    /// The `relates_to_event_id` field.
    pub relates_to_event_id: String,
    /// The `relation_type` field.
    pub relation_type: String,
    /// The `sender` field.
    pub sender: String,
    /// The `origin_server_ts` field.
    pub origin_server_ts: i64,
    /// The `content` field.
    pub content: serde_json::Value,
    /// The `is_redacted` field.
    pub is_redacted: bool,
    /// The `created_ts` field.
    pub created_ts: i64,
}

/// The `CreateRelationParams` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRelationParams {
    /// The `room_id` field.
    pub room_id: String,
    /// The `event_id` field.
    pub event_id: String,
    /// The `relates_to_event_id` field.
    pub relates_to_event_id: String,
    /// The `relation_type` field.
    pub relation_type: String,
    /// The `sender` field.
    pub sender: String,
    /// The `origin_server_ts` field.
    pub origin_server_ts: i64,
    /// The `content` field.
    pub content: serde_json::Value,
}

/// The `RelationQueryParams` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelationQueryParams {
    /// The `room_id` field.
    pub room_id: String,
    /// The `relates_to_event_id` field.
    pub relates_to_event_id: String,
    /// The `relation_type` field.
    pub relation_type: Option<String>,
    /// Filter on the `type` of the **related** event (`/relations/.../{eventType}`).
    /// `None` ＝ 不过滤。事件类型来自 `events.event_type`：`event_relations` 只记录
    /// 关系类型，被关联事件是什么类型只有 `events` 表知道。
    pub event_type: Option<String>,
    /// The `limit` field.
    pub limit: Option<i32>,
    /// The `from` field.
    pub from: Option<String>,
    /// The `direction` field.
    pub direction: Option<String>,
    /// MSC3981: also traverse the relations of related events, instead of only
    /// returning the relations of `relates_to_event_id` itself.
    pub recurse: bool,
}

/// MSC3981 recursion budget, counted in relation hops from the requested event.
///
/// With `recurse = true` the traversal follows relation edges while the
/// traversed event's depth is `<= MSC3981_RECURSION_DEPTH`; the direct relations
/// sit at depth `0`, so the deepest event a response can contain is 4 hops away
/// from the requested event. The value is reported to clients as
/// `recursion_depth` and is deliberately identical to upstream Synapse
/// (`synapse/storage/databases/main/relations.py`) so that clients which compare
/// the advertised depth against their own recursion behave the same way against
/// both servers.
pub const MSC3981_RECURSION_DEPTH: i32 = 3;

/// A `/relations` row together with the topological ordering key the query
/// sorted and paginated on.
///
/// MSC3981 requires `/relations` to return events in topological order — the
/// order `/messages` returns the same events in for the same `dir` — for the
/// recursive and the non-recursive query alike. That key is
/// `events.stream_ordering`, which is why the query joins `events`. Relation
/// rows whose event has no `events` row (representable, since
/// `event_relations.event_id` carries no foreign key) fall back to the
/// relation's own `origin_server_ts` instead.
#[derive(Debug, Clone)]
pub struct OrderedEventRelation {
    /// The `id` field.
    pub id: i64,
    /// The `room_id` field.
    pub room_id: String,
    /// The `event_id` field.
    pub event_id: String,
    /// 被关联事件**自身**的 `events.event_type`（如 `m.reaction` / `m.room.message`）。
    ///
    /// 不要与 [`Self::relation_type`] 混淆：后者是 `m.annotation` / `m.replace` / …
    /// 这一列正是 `GET /relations` 响应里 `chunk[].type` 的来源 —— spec 要求它是事件
    /// 自己的类型（Synapse 亦然），客户端据此区分 reaction / 消息 / redaction。
    ///
    /// `event_relations.event_id` 没有外键，孤儿行（仅测试夹具可构造）没有事件类型，
    /// 与查询里的 `COALESCE(e.event_type, '')` 一致地取空串。
    pub event_type: String,
    /// The `relates_to_event_id` field.
    pub relates_to_event_id: String,
    /// The `relation_type` field.
    pub relation_type: String,
    /// The `sender` field.
    pub sender: String,
    /// The `origin_server_ts` field.
    pub origin_server_ts: i64,
    /// The `content` field.
    pub content: serde_json::Value,
    /// The `is_redacted` field.
    pub is_redacted: bool,
    /// The `created_ts` field.
    pub created_ts: i64,
    /// The topological ordering key (see the type-level docs).
    pub stream_ordering: i64,
}

/// The `AggregationResult` struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AggregationResult {
    /// The `relation_type` field.
    pub relation_type: String,
    /// The `key` field.
    pub key: Option<String>,
    /// The `count` field.
    pub count: i64,
    /// The `sender` field.
    pub sender: Option<String>,
}

// ── Trait ───────────────────────────────────────────────────────────────

/// The `RelationsStoreApi` trait.
#[async_trait]
pub trait RelationsStoreApi: Send + Sync {
    /// See [`create_relation`].
    async fn create_relation(&self, params: CreateRelationParams) -> Result<EventRelation, sqlx::Error>;
    /// DB-03-a: transactional variant of `create_relation` for use within a
    /// caller-managed transaction (e.g. `send_message` writes both an event
    /// and a relation that must commit or roll back atomically).
    async fn create_relation_in_tx(
        &self,
        params: CreateRelationParams,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<EventRelation, sqlx::Error>;
    /// See [`get_relation`].
    async fn get_relation(&self, room_id: &str, event_id: &str) -> Result<Option<EventRelation>, sqlx::Error>;
    /// See [`get_relations`].
    async fn get_relations(&self, params: RelationQueryParams) -> Result<Vec<OrderedEventRelation>, sqlx::Error>;
    /// See [`count_relations`].
    async fn count_relations(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        relation_type: Option<&str>,
        event_type: Option<&str>,
    ) -> Result<i64, sqlx::Error>;
    /// See [`get_replacement`].
    async fn get_replacement(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        sender: &str,
    ) -> Result<Option<EventRelation>, sqlx::Error>;
    /// See [`aggregate_annotations`].
    async fn aggregate_annotations(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        visible_from_ts: i64,
        limit: i64,
    ) -> Result<Vec<AggregationResult>, sqlx::Error>;
    /// See [`redact_relation`].
    async fn redact_relation(&self, room_id: &str, event_id: &str) -> Result<(), sqlx::Error>;
    /// See [`relation_exists`].
    async fn relation_exists(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        relation_type: &str,
        sender: &str,
    ) -> Result<bool, sqlx::Error>;
    /// See [`annotation_exists`].
    ///
    /// BUS-24: annotations are keyed by the emoji in `m.relates_to.key`, so an
    /// existence probe that ignores the key reports `👍` as present when only
    /// `👎` exists. The default (used by lightweight mocks) falls back to the
    /// key-less probe; [`RelationsStorage`] overrides it with a key-aware query.
    async fn annotation_exists(
        &self,
        room_id: &str,
        relates_to_event_id: &str,
        sender: &str,
        key: &str,
    ) -> Result<bool, sqlx::Error> {
        let _ = key;
        self.relation_exists(room_id, relates_to_event_id, "m.annotation", sender).await
    }
}

/// The `RelationsStorage` struct.
#[derive(Clone)]
pub struct RelationsStorage {
    /// The `pool` field.
    pub pool: Arc<Pool<Postgres>>,
}

impl RelationsStorage {
    /// See [`new`].
    pub fn new(pool: &Arc<Pool<Postgres>>) -> Self {
        Self { pool: pool.clone() }
    }
}
